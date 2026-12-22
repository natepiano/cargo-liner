//! Read a ticket decision in one ledger snapshot.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Once;

use rusqlite::Connection;
use rusqlite::OpenFlags;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::build;
use super::build::Decision;
use super::build_marks::BuildInputs;
use super::bulk::Person;
use super::bulk::Release;
use super::candidates::Candidates;
use super::fold::Member;
use super::proof_rows;
use super::proof_rows::ProofRows;
use super::quiet::FollowInputs;
use super::recheck;
use super::test_files;
use super::yield_couplings;
use super::yield_path;
use super::yield_path::PathYield;
use super::yields;
use crate::applied_tickets::AppliedTickets;
use crate::binding;
use crate::binding::Pair;
use crate::blob_reader::BlobReader;
use crate::declaration_reading::ApprovalSnapshot;
use crate::facts;
use crate::finding;
use crate::finding::FindingFailure;
use crate::finding::FindingRequest;
use crate::finding::RuleFindingReader;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::SearchFiles;
use crate::finding_source::TreeBlobs;
use crate::finding_source::TreeFile;
use crate::footprint::NameSearch;
use crate::footprint::ReservationRequest;
use crate::footprint::TicketReservation;
use crate::ledger_read;
use crate::ledger_read::FindingEdit;
use crate::ledger_read::FindingLookup;
use crate::ledger_read::LedgerRevision;
use crate::ledger_read::LedgerSnapshot;
use crate::next::TicketFollow;
use crate::rename_admission;
use crate::rename_applied;
use crate::request::NameWordClass;
use crate::rule_snapshot::RuleSnapshot;
use crate::stage_times;
use crate::stage_times::Stage;
use crate::tip_view;
use super::yield_path::ProposalYield;
use rusqlite::functions::FunctionFlags;

/// The caller checks the finding and revision again after this repository read.
#[derive(Deserialize)]
pub(super) struct AppliedEdit {
    pub(super) path:   String,
    pub(super) kind:   String,
    pub(super) before: String,
    pub(super) after:  String,
    pub(super) line:   usize,
    pub(super) text:   String,
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    YieldProof {
        id:          String,
        proposal:    ProposalYield,
        reservation: Value,
        word_class:  NameWordClass,
    },
    ProofRows {
        groups:  Vec<ProofRows>,
        request: Box<Request>,
    },
    CheckedRead {
        requirements: super::ReaderRequirements,
        request:      PendingRead,
    },
    Reservation(ReservationRequest),
    WidenOverlap {
        id:    String,
        paths: Vec<String>,
    },
    Candidates {
        decision: Candidates,
    },
    BuildProof {
        inputs: BuildInputs,
    },
    Build {
        decision: Decision,
    },
    RecheckMerged {
        policy: Option<PathBuf>,
    },
    ShareCheckpoint {
        ids: Vec<String>,
    },
    BindingRenames {
        id:     String,
        paths:  Vec<String>,
        commit: String,
    },
    BulkRelease(Release),
    TicketRefuse(Person),
    Withdrawal,
    QuietFollow(FollowInputs),
    Fold {
        id: Option<String>,
    },
    FoldMembers {
        members: Vec<Member>,
    },
    Unfold,
    Follow(TicketFollow),
    NameDomain {
        commit: String,
        files:  SearchFiles,
    },
    FilesNaming {
        commit:     String,
        names:      Vec<String>,
        files:      SearchFiles,
        word_class: NameWordClass,
    },
    RenameProofs {
        applied_only: Option<AppliedEdit>,
        merge_edits:  Option<Vec<AppliedEdit>>,
        merge_branch: Option<String>,
        policy:       Option<PathBuf>,
        commit:       Option<String>,
        ids:          Vec<String>,
    },
    OutsideRename {
        rules: PathBuf,
        ids:   Vec<String>,
    },
    #[serde(rename = "yield_couplings")]
    Couplings {
        commit: String,
        freed:  Vec<String>,
        kept:   Vec<String>,
    },
    #[serde(rename = "yield_path")]
    Path {
        reservation: Option<NameWordClass>,
        id:          String,
        path:        String,
    },
    #[serde(rename = "yield_findings")]
    Findings {
        id:    String,
        named: Vec<String>,
    },
}

pub(super) fn revision(db: &Connection) -> Result<u64, Box<dyn Error>> {
    match LedgerRevision::read(db)? {
        LedgerRevision::Revision(number) => Ok(number),
        LedgerRevision::Absent => Err("the ledger has no revision".into()),
    }
}

// Report a reader mismatch first, even when the two versions use different request fields.
struct PendingRead(Result<Box<Request>, String>);

impl<'de> Deserialize<'de> for PendingRead {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        Ok(Self(
            Box::<Request>::deserialize(input).map_err(|error| error.to_string()),
        ))
    }
}

pub(super) fn requested(input: &str) -> Result<Option<Value>, serde_json::Error> {
    let value: Value = serde_json::from_str(input)?;
    Ok(value.get("operation").is_some().then_some(value))
}

fn checked_request(input: Value) -> Result<Request, Box<dyn Error>> {
    match serde_json::from_value(input)? {
        Request::CheckedRead {
            requirements,
            request,
        } => {
            requirements.check()?;
            Ok(*request.0?)
        },
        request => Ok(request),
    }
}

#[derive(Debug, thiserror::Error)]
#[error("ledger changed during {0}")]
pub(super) struct LedgerChanged(pub(super) &'static str);

pub(crate) fn read(
    ledger: &Path,
    repo: &Path,
    action: &str,
    input: Value,
) -> Result<Value, Box<dyn Error>> {
    let request = checked_request(input)?;
    select_search_locale();
    match stage_times::record(|| decide(ledger, repo, action, request)) {
        Err(error) if error.is::<LedgerChanged>() => {
            Ok(json!({"status":"changed","message":error.to_string()}))
        },
        result => result,
    }
}

pub(super) struct CheckpointProofs {
    pub(super) findings: Vec<Value>,
    at_checkpoint:       bool,
}

pub(super) fn checkpoint_proofs(
    repo: &Path,
    ids: &[String],
    edits: &[AppliedEdit],
    target: &str,
    branch: &str,
) -> Result<Option<CheckpointProofs>, Box<dyn Error>> {
    if edits.len() != ids.len()
        || edits.iter().any(|edit| {
            edit.kind != "rename" || !rename_admission::is_qualified_pair(&edit.before, &edit.after)
        })
    {
        return Ok(None);
    }
    // Only local names need the anchor and companions.
    let reader = BlobReader::open(repo)?;
    let paths = edits.iter().map(|edit| edit.path.as_str()).collect();
    let Some(blobs) = reader.checkpoint_blobs(target, &paths) else {
        return Ok(None);
    };
    let mut findings = Vec::with_capacity(ids.len());
    for (id, edit) in ids.iter().zip(edits) {
        let change = FindingEdit {
            kind:   edit.kind.clone().into(),
            before: edit.before.clone(),
            after:  edit.after.clone(),
        };
        let Some(applied) = blobs
            .get(edit.path.as_str())
            .and_then(|bytes| rename_applied::checkpoint_edit(&change, &edit.path, bytes))
        else {
            return Ok(None);
        };
        findings.push(json!({"id":id,"rename_admission":{"status":"non_local_reference_companion"},"rename_applied":applied}));
    }
    Ok(Some(CheckpointProofs {
        findings,
        at_checkpoint: reader.branch_at_checkpoint(branch, target),
    }))
}

fn decide(
    ledger: &Path,
    repo: &Path,
    action: &str,
    request: Request,
) -> Result<Value, Box<dyn Error>> {
    if action == "checkpoint"
        && let Request::RenameProofs {
            merge_edits: Some(edits),
            merge_branch,
            ids,
            commit: Some(target),
            ..
        } = &request
        && let Some(CheckpointProofs {
            findings,
            at_checkpoint,
        }) = checkpoint_proofs(
            repo,
            ids,
            edits,
            target,
            merge_branch.as_deref().unwrap_or_default(),
        )?
    {
        return Ok(json!({"findings":findings,"at_checkpoint":at_checkpoint}));
    }
    if let Request::ProofRows { groups, request } = request {
        if action != "checkpoint" {
            return Err("ticket action does not match read operation".into());
        }
        let db = proof_connection(groups)?;
        if let Request::YieldProof {
            id,
            proposal,
            mut reservation,
            word_class,
        } = *request
        {
            let mut source = FindingSource::open(repo)?;
            let mut reply = yields::check_couplings(&db, &mut source, &id, proposal)?;
            if let Some(error) = reservation["error"].as_str() {
                return Err(error.to_owned().into());
            }
            if let Some(input) = reservation
                .as_object_mut()
                .and_then(|row| row.remove("search"))
            {
                let result =
                    TicketReservation::complete_with_source(&mut source, input, word_class)?;
                if let Some(plan) = result.get("plan") {
                    reply["candidate"] = plan.clone();
                } else {
                    reservation["refused"] = result["refused"].clone();
                }
            }
            reply["reservation"] = reservation;
            return Ok(reply);
        }
        return read_inputs(db, repo, action, *request);
    }
    if let Request::BuildProof { inputs } = request {
        if action != "checkpoint" {
            return Err("ticket action does not match read operation".into());
        }
        return build::prove(repo, inputs);
    }
    if let Request::Follow(follow) = request {
        if action != "checkpoint" {
            return Err("ticket action does not match read operation".into());
        }
        return follow.read(repo, ledger);
    }
    if let Request::NameDomain { commit, files } = request {
        if action != "checkpoint" {
            return Err("ticket action does not match read operation".into());
        }
        return name_domain(repo, &commit, files);
    }
    if let Request::FilesNaming {
        commit,
        names,
        files,
        word_class,
    } = request
    {
        if action != "checkpoint" {
            return Err("ticket action does not match read operation".into());
        }
        return files_naming(repo, &commit, names, files, word_class);
    }
    if let Request::FoldMembers { members } = request {
        if action != "checkpoint" {
            return Err("ticket action does not match read operation".into());
        }
        // The writer checks the proposed identity against its own uncommitted rows.
        return test_files::from_members(repo, members, |_| Ok(true));
    }
    stage_times::during!(Stage::Ledger, || read_snapshot(
        ledger, repo, action, request
    ))
}

fn read_snapshot(
    ledger: &Path,
    repo: &Path,
    action: &str,
    request: Request,
) -> Result<Value, Box<dyn Error>> {
    let db = Connection::open_with_flags(ledger, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(super::WRITE_TIMEOUT)?;
    read_inputs(db, repo, action, request)
}

// Expose only request data to the existing proof queries. Views store no rows.
// All identifiers come from Evidence. The SQL never includes ledger values.
fn proof_connection(groups: Vec<ProofRows>) -> Result<Connection, Box<dyn Error>> {

    let db = Connection::open_in_memory()?;
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_INNOCUOUS;
    for ProofRows { evidence, rows } in groups {
        let (table, columns) = evidence.columns();
        if table == "active_judgments" {
            // Coverage prepares both queries. Superseding uses only active judgments.
            db.execute_batch("CREATE VIEW judgments AS SELECT * FROM active_judgments")?;
        }
        let fields = columns
            .split(',')
            .enumerate()
            .map(|(index, name)| format!("value->>{index} AS {name}"))
            .collect::<Vec<_>>()
            .join(",");
        db.create_scalar_function(format!("proof_{table}").as_str(), 0, flags, move |_| {
            Ok(rows.clone())
        })?;
        db.execute_batch(&format!(
            "CREATE VIEW {table} AS SELECT key AS rowid,{fields} FROM json_each(proof_{table}())"
        ))?;
    }
    db.execute_batch("PRAGMA query_only=ON")?;
    Ok(db)
}

fn read_inputs(
    mut db: Connection,
    repo: &Path,
    action: &str,
    request: Request,
) -> Result<Value, Box<dyn Error>> {
    let tx = db.transaction()?;
    let reply = match (action, request) {
        (
            "checkpoint",
            Request::RenameProofs {
                applied_only,
                ids,
                policy,
                commit,
                ..
            },
        ) => rename_proofs(&tx, repo, applied_only, ids, policy, commit)?,
        ("checkpoint", Request::WidenOverlap { id, paths }) => {
            ReservationRequest::widen_overlap(&tx, repo, &id, paths)?
        },
        ("checkpoint", Request::Reservation(plan)) => plan.read(&tx, repo)?,
        ("checkpoint", Request::Candidates { decision }) => decision.read(&tx, repo)?,
        ("checkpoint", Request::Build { decision }) => build::read(&tx, repo, decision)?,
        ("checkpoint", Request::RecheckMerged { policy }) => {
            recheck::merged(&tx, repo, policy.as_deref())?
        },
        ("checkpoint", Request::ShareCheckpoint { ids }) => {
            proof_rows::share(&tx, ids, revision(&tx)?)?
        },
        ("checkpoint", Request::BindingRenames { id, paths, commit }) => {
            json!({"revision":revision(&tx)?,"renames":AppliedTickets::new(&tx,&commit).binding_renames(&id,&paths)?})
        },
        ("checkpoint", Request::BulkRelease(request)) => request.read(&tx, repo, false)?,
        ("checkpoint", Request::TicketRefuse(request)) => {
            request.release()?.read(&tx, repo, true)?
        },
        ("checkpoint", Request::Withdrawal) => finding::withdrawal_plan(&tx, repo)?,
        ("checkpoint", Request::QuietFollow(inputs)) => inputs.read(&tx, repo)?,
        ("checkpoint", Request::Fold { id }) => test_files::fold(&tx, repo, id.as_deref())?,
        ("checkpoint", Request::Unfold) => test_files::unfold(&tx)?,
        (
            "yield-path",
            Request::Couplings {
                commit,
                freed,
                kept,
            },
        ) => json!(yield_couplings::read(&tx, repo, &commit, &freed, &kept)?),
        (
            "yield-path",
            Request::Path {
                id,
                path,
                reservation,
            },
        ) => {
            let path = TicketReservation::relative(&path)?;
            let mut reply = match yield_path::select(&tx, &id, path.clone())? {
                PathYield::Local(reply) => reply,
                PathYield::Proposal(proposal) => {
                    yields::check_couplings(&tx, &mut FindingSource::open(repo)?, &id, proposal)?
                },
            };
            if let Some(word_class) = reservation
                && reply["status"] == "ready"
            {
                reply["reservation"] = ReservationRequest::after_yield(
                    &tx,
                    id,
                    path,
                    serde_json::from_value(reply["freed"].clone())?,
                    word_class,
                )?
                .read(&tx, repo)?;
            }
            reply
        },
        ("yield-findings", Request::Findings { id, named }) => {
            yields::findings(&tx, repo, &id, &named)?
        },
        ("checkpoint", Request::OutsideRename { rules, ids }) => outside(&tx, repo, &rules, &ids)?,
        _ => return Err("ticket action does not match read operation".into()),
    };
    tx.commit()?;
    Ok(reply)
}

fn rename_proofs(
    db: &Connection,
    repo: &Path,
    applied_only: Option<AppliedEdit>,
    ids: Vec<String>,
    policy: Option<PathBuf>,
    commit: Option<String>,
) -> Result<Value, Box<dyn Error>> {
    let mut source = FindingSource::open(repo)?;
    if let (Some(edit), [id], Some(target)) = (applied_only, ids.as_slice(), commit.as_ref())
        && matches!(
            binding::read_pair(&edit.kind, &edit.before, &edit.after, edit.line, &edit.text),
            Pair::NonLocal
        )
    {
        if target.is_empty() || target.starts_with('-') {
            return Err(FindingFailure::Usage.into());
        }
        let CommitResolution::Resolved(tip) = source.resolve_commit(target)? else {
            return Err(FindingFailure::UnresolvedRenameTarget(target.clone()).into());
        };
        let tip = tip.clone();
        let change = FindingEdit {
            kind:   edit.kind.into(),
            before: edit.before,
            after:  edit.after,
        };
        let answer = rename_applied::applied_at(&change, &edit.path, &tip, &mut source).map_err(
            |error| FindingFailure::Applied {
                id: id.clone(),
                path: edit.path,
                tip,
                source: Box::new(error),
            },
        )?;
        return Ok(json!({"applied":answer}));
    }
    let proof = FindingRequest::rename_proofs(&mut source, db, ids, policy, commit)?;
    Ok(serde_json::to_value(proof)?)
}

fn outside(
    db: &Connection,
    repo: &Path,
    rules: &Path,
    ids: &[String],
) -> Result<Value, Box<dyn Error>> {
    let tip = ledger_read::read_synced_tip(db)?;
    let revision = LedgerRevision::read(db)?;
    let (sites, built) = LedgerSnapshot::read_sites_in(db, &tip, ids)?;
    let mut reader = RuleFindingReader::new(
        RuleSnapshot::read(rules)?,
        ApprovalSnapshot::default(),
        built,
    );
    let mut source = FindingSource::open(repo)?;
    let mut findings = Vec::with_capacity(ids.len());
    for (id, site) in ids.iter().zip(sites) {
        let mut row = match site {
            FindingLookup::Unknown => json!({"status":"unknown_finding"}),
            FindingLookup::Held(held) => {
                serde_json::to_value(reader.outside_proof(&held, &tip, &mut source)?)?
            },
        };
        row["id"] = json!(id);
        findings.push(row);
    }
    Ok(json!({"observed":{"synced_tip":tip,"ledger_revision":revision},"findings":findings}))
}

/// Dynamic declaration searches share the words of each blob in a domain.
fn name_domain(repo: &Path, revision: &str, files: SearchFiles) -> Result<Value, Box<dyn Error>> {
    let mut source = FindingSource::open(repo)?;
    let CommitResolution::Resolved(commit) = source.resolve_commit(revision)? else {
        return Err(format!("cannot resolve search commit {revision:?}").into());
    };
    let commit = commit.clone();
    let TreeBlobs::Listed(entries) = source.tree(&commit)? else {
        return Err(FindingSourceFailure::UndecodableSyncedTree(commit).into());
    };
    let entries = Rc::clone(entries);
    let mut paths = Vec::new();
    let mut words = BTreeMap::new();
    for (path, entry) in entries.iter() {
        if !entry.is_regular_file()
            || !(tip_view::is_rust_path(path)
                || files == SearchFiles::RustAndMarkdown && tip_view::is_markdown_path(path))
        {
            continue;
        }
        paths.push((path, &entry.object));
        if words.contains_key(&entry.object) {
            continue;
        }
        let names = match source.raw_file(&commit, path) {
            Ok(TreeFile::Bytes(bytes)) => Some(facts::ascii_names(bytes)),
            Ok(_) | Err(FindingSourceFailure::MissingBlob(_)) => None,
            Err(error) => return Err(error.into()),
        };
        words.insert(entry.object.clone(), names);
    }
    Ok(json!({"commit":commit,"paths":paths,"words":words}))
}

fn files_naming(
    repo: &Path,
    revision: &str,
    names: Vec<String>,
    files: SearchFiles,
    class: NameWordClass,
) -> Result<Value, Box<dyn Error>> {
    let mut source = FindingSource::open(repo)?;
    let CommitResolution::Resolved(commit) = source.resolve_commit(revision)? else {
        return Err(format!("cannot resolve search commit {revision:?}").into());
    };
    let commit = commit.clone();
    let mut paths = vec![Vec::new(); names.len()];
    let mut search = NameSearch::new(names.into_iter().map(|name| (name, files)).collect(), class)?;
    search.scan(&mut source, &commit, |index, _, path, _| {
        paths[index].push(path.to_owned());
    })?;
    Ok(json!({"commit":commit,"paths":paths}))
}

#[allow(
    unsafe_code,
    reason = "POSIX name searches use the host character class."
)]
pub(crate) fn select_search_locale() {
    static LOCALE: Once = std::sync::Once::new();
    LOCALE.call_once(|| {
        // SAFETY: The ticket command selects the locale before it opens the repository or starts
        // threads.
        unsafe {
            libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
        }
    });
}

#[test]
fn checked_read_accepts_a_ticket_object() -> Result<(), Box<dyn Error>> {
    let input = json!({
        "operation": "checked_read",
        "requirements": {
            "build": env!("CARGO_STYLE_PROGRAM_VERSION"),
            "protocol": crate::constants::PROTOCOL_VERSION,
            "ticket": super::store::PROTOCOL,
            "minimum": [0, 0, 0]
        },
        "request": {"operation": "yield_path", "id": "7", "path": "src/lib.rs"}
    });
    assert!(
        matches!(checked_request(input)?, Request::Path { id, path, .. } if id == "7" && path == "src/lib.rs")
    );
    Ok(())
}
