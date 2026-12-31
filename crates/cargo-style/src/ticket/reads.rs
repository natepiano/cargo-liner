//! Read a ticket decision in one ledger snapshot.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Once;

use rusqlite::Connection;
use rusqlite::OpenFlags;
use rusqlite::functions::FunctionFlags;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::build;
use super::build::Decision;
use super::build_marks::BuildInputs;
use super::bulk::TicketRefusal;
use super::candidates::Candidates;
use super::fold::Member;
use super::proof_rows;
use super::proof_rows::ProofRows;
use super::recheck;
use super::test_files;
use super::test_files::Families;
use super::yield_couplings;
use super::yield_path;
use super::yield_path::PathYield;
use super::yield_path::ProposalYield;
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
use crate::ledger_read::FindingKind;
use crate::ledger_read::FindingLookup;
use crate::ledger_read::LedgerRevision;
use crate::ledger_read::LedgerSnapshot;
use crate::next::TicketFollow;
use crate::rename_admission;
use crate::rename_admission::PolicyInput;
use crate::rename_applied;
use crate::rename_classifiers::FileRenamePlan;
use crate::rename_classifiers::RenameClassifiers;
use crate::rename_classifiers::RenameIntent;
use crate::request::NameWordClass;
use crate::rule_snapshot::RuleSnapshot;
use crate::stage_times;
use crate::stage_times::Stage;
use crate::tip_view;

#[derive(Deserialize)]
struct RenameFinding {
    id:     String,
    path:   String,
    kind:   String,
    before: String,
    after:  String,
}

pub(super) fn finding_renames(input: &str) -> Result<Value, Box<dyn Error>> {
    let [rows]: [Vec<RenameFinding>; 1] = serde_json::from_str(input)?;
    let only_renames = rows.iter().all(|row| row.kind == "rename");
    let parser = RenameClassifiers::new()?;
    let mut findings = Vec::new();
    let mut plans = BTreeMap::new();
    let mut pairs = Vec::new();
    for RenameFinding {
        id,
        path,
        kind,
        before,
        after,
    } in rows
    {
        let edit = FindingEdit {
            kind: FindingKind::from(kind),
            before,
            after,
        };
        let own_file_rename = match RenameIntent::read(&path, &edit) {
            RenameIntent::Unparsed => {
                return Ok(
                    json!({"reason":format!("{id}: cannot parse all file renames in {path}")}),
                );
            },
            RenameIntent::FileMoves(plan) => {
                plans.insert(id.clone(), plan);
                false
            },
            RenameIntent::Qualified(pair) => {
                if only_renames {
                    let mut qualifier = pair.owner.split("::").collect::<Vec<_>>();
                    let parent = qualifier.pop().unwrap_or_default();
                    pairs.push(json!({"qualifier":qualifier,"parent":parent,"old":pair.old,"new":pair.new}));
                }
                !only_renames
            },
            RenameIntent::Binding { .. } => true,
            RenameIntent::OtherKind => false,
        };
        let splits = parser.split_destinations(&path, &edit)?;
        findings.push((
            id,
            matches!(edit.kind, FindingKind::Rename),
            splits,
            own_file_rename,
        ));
    }
    let reused = FileRenamePlan::reused_paths(plans.values());
    if !reused.is_empty() {
        let paths = reused.into_iter().collect::<Vec<_>>().join(", ");
        return Ok(json!({"reason":format!("paths used in more than one file rename: {paths}")}));
    }
    let findings: Vec<_> = findings.into_iter().map(|(id, rename, splits, own_file_rename)| {
        let moves: Vec<_> = plans.get(&id).filter(|_| rename).into_iter().flat_map(FileRenamePlan::moves)
            .map(|item| json!({"old":item.old,"new":item.new})).collect();
        json!({"id":id,"moves":moves,"splits":splits,"own_file_rename":own_file_rename && moves.is_empty()})
    }).collect();
    Ok(json!({"findings":findings,"pairs":pairs}))
}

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
        request: Box<Self>,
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
    TicketRefuse(TicketRefusal),
    Withdrawal,
    Fold {
        id: Option<String>,
    },
    FoldMembers {
        members:  Vec<Member>,
        #[serde(default)]
        families: Families,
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
    if let Request::FoldMembers { members, families } = request {
        if action != "checkpoint" {
            return Err("ticket action does not match read operation".into());
        }
        // The writer checks the proposed identity against its own uncommitted rows.
        return test_files::from_members(repo, members, families, |_| Ok(true));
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
        ) => {
            let policy = policy.map_or(PolicyInput::ErrorOnMissingFlag, PolicyInput::from);
            rename_proofs(&tx, repo, applied_only, ids, &policy, commit)?
        },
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
        ("checkpoint", Request::TicketRefuse(request)) => request.release()?.read(&tx, repo)?,
        ("checkpoint", Request::Withdrawal) => finding::withdrawal_plan(&tx, repo)?,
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
    policy: &PolicyInput,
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

#[cfg(test)]
mod finding_decisions {
    use std::env;
    use std::error::Error;
    #[cfg(target_os = "linux")]
    use std::ffi::OsStr;
    use std::fs;
    #[cfg(target_os = "linux")]
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;
    use std::process::Command;

    use serde_json::Value;
    use serde_json::json;

    use super::checked_request;
    use super::decide;
    use super::finding_renames;
    use crate::finding_anchor;
    use crate::test_process;

    fn git(repo: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = test_process::output(
            test_process::git_command()
                .current_dir(repo)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(args),
        )?;
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    fn commit(repo: &Path) -> Result<String, Box<dyn Error>> {
        git(repo, &["add", "."])?;
        git(repo, &["commit", "-qm", "Record source"])?;
        git(repo, &["rev-parse", "HEAD"])
    }

    #[cfg(target_os = "linux")]
    fn assert_undecodable_name_fails(repo: &Path, base: &str) -> Result<(), Box<dyn Error>> {
        fs::write(repo.join(OsStr::from_bytes(b"invalid-\xff")), "unrelated")?;
        let invalid = commit(repo)?;
        let bad_tree = json!({"repo":repo,"sites":[{"candidates":[invalid,base],
            "path":"changed","line":1,"expected":"site"}]});
        let failure = finding_anchor::ticket_anchor(&bad_tree.to_string())?;
        assert!(
            failure["git_error"]
                .as_str()
                .is_some_and(|message| message.contains(&invalid)),
            "{failure}"
        );
        Ok(())
    }

    #[test]
    fn anchor_coordinates() -> Result<(), Box<dyn Error>> {
        let folder = test_process::private_directory("ticket-anchor-");
        let repo = folder.path();
        git(repo, &["init", "-q", "--object-format=sha1"])?;
        let cases: [(&str, &[u8], &[u8]); 7] = [
            ("equal", b"same\n", b"same\n"),
            ("empty", b"", b""),
            ("crlf", b"site\r\nold\r\n", b"site\r\nnew\r\n"),
            ("changed", b"old\n", b"site\n"),
            ("moved", b"site\n", b"added\nsite\n"),
            ("encoding", b"site\n\xff", b"site\n"),
            ("stable", b"site\nold\n", b"site\nnew\n"),
        ];
        for (path, before, _) in cases {
            fs::write(repo.join(path), before)?;
        }
        fs::write(repo.join("original"), "site\n")?;
        let base = commit(repo)?;
        fs::rename(repo.join("original"), repo.join("renamed"))?;
        for (path, _, after) in cases {
            fs::write(repo.join(path), after)?;
        }
        let tip = commit(repo)?;
        let mut sites = Vec::new();
        let mut answers = Vec::new();
        for (path, line, checkpoint, prior, answer) in [
            ("equal", 1, &tip, &base, json!({"commit":base})),
            ("empty", 1, &tip, &base, json!({"commit":base})),
            ("crlf", 1, &tip, &base, json!({"commit":base})),
            ("original", 1, &tip, &base, json!({"commit":base})),
            ("renamed", 1, &tip, &base, json!({"commit":tip})),
            ("changed", 1, &tip, &base, json!({"commit":tip})),
            ("moved", 1, &tip, &base, json!({"commit":base})),
            ("encoding", 1, &tip, &base, json!({"commit":tip})),
            ("stable", 1, &tip, &base, json!({"commit":base})),
            (
                "stable",
                1,
                &base,
                &tip,
                json!({"reason":"source anchor is ambiguous between base and checkpoint"}),
            ),
            (
                "changed",
                3,
                &tip,
                &base,
                json!({"reason":"no source anchor matches the stored coordinate"}),
            ),
        ] {
            sites.push(
                json!({"candidates":[checkpoint,prior],"path":path,"line":line,"expected":"site"}),
            );
            let mut expected = answer;
            let revisions: &[&String] = match path {
                "equal" | "empty" => &[],
                "original" => &[&base],
                "renamed" => &[&tip],
                _ => &[&base, &tip],
            };
            let mut objects = Vec::new();
            for revision in revisions {
                objects.push(git(repo, &["rev-parse", &format!("{revision}:{path}")])?);
            }
            objects.sort_unstable();
            expected["objects"] = json!(objects);
            expected["commits"] = json!([checkpoint, prior]);
            answers.push(expected);
        }
        let input = json!({"repo":repo,"sites":sites});
        let expected = json!({"anchors":answers});
        assert_eq!(
            finding_anchor::ticket_anchor(&input.to_string())?,
            expected,
            "{input}"
        );

        #[cfg(target_os = "linux")]
        assert_undecodable_name_fails(repo, &base)?;
        let missing = git(repo, &["rev-parse", "HEAD:changed"])?;
        fs::remove_file(
            repo.join(".git/objects")
                .join(&missing[..2])
                .join(&missing[2..]),
        )?;
        let failure = finding_anchor::ticket_anchor(&input.to_string())?;
        assert!(
            failure["git_error"]
                .as_str()
                .is_some_and(|message| message.contains(&missing)),
            "{failure}"
        );
        Ok(())
    }

    #[test]
    fn one_diff_for_a_hundred_sites() -> Result<(), Box<dyn Error>> {
        const BATCH: &str = "CARGO_STYLE_TEST_ANCHOR_BATCH";
        if let Some(input) = env::var_os(BATCH) {
            let request = fs::read_to_string(input)?;
            let reply = finding_anchor::ticket_anchor(&request)?;
            assert_eq!(finding_anchor::ANCHOR_SOURCE_READS.get(), 2);
            let input: Value = serde_json::from_str(&request)?;
            let commits = &input["sites"][0]["candidates"];
            let answers = reply["anchors"].as_array().ok_or("missing answers")?;
            assert_eq!(answers.len(), 100);
            for answer in answers {
                assert_eq!(answer["commit"], commits[1]);
                assert_eq!(&answer["commits"], commits);
            }
            return Ok(());
        }
        let folder = test_process::private_directory("ticket-anchor-batch-");
        let repo = folder.path();
        git(repo, &["init", "-q", "--object-format=sha1"])?;
        let lines = "site\n".repeat(100);
        fs::write(repo.join("source"), format!("{lines}before\n"))?;
        let base = commit(repo)?;
        fs::write(repo.join("source"), format!("{lines}after\n"))?;
        let tip = commit(repo)?;
        let sites: Vec<_> = (1..=100)
            .map(|line| {
                json!({
                    "candidates":[tip,base],"path":"source","line":line,"expected":"site"
                })
            })
            .collect();
        let request = repo.join("batch.json");
        fs::write(
            &request,
            serde_json::to_vec(&json!({"repo":repo,"sites":sites}))?,
        )?;
        let trace = repo.join("events");
        let output = test_process::output(
            Command::new(env::current_exe()?)
                .args([
                    "--exact",
                    "ticket::reads::finding_decisions::one_diff_for_a_hundred_sites",
                ])
                .env(BATCH, request)
                .env("GIT_TRACE2_EVENT", &trace),
        )?;
        assert!(output.status.success(), "{output:?}");
        let events = fs::read_to_string(trace)?;
        let mut starts = Vec::new();
        for line in events.lines() {
            let event: Value = serde_json::from_str(line)?;
            if event["event"] == "start" {
                starts.push(event);
            }
        }
        assert_eq!(
            starts
                .iter()
                .filter(|event| event["argv"][3] == "diff")
                .count(),
            1,
            "{events}"
        );
        assert_eq!(starts.len(), 1, "{events}");
        Ok(())
    }

    #[test]
    fn rename_answers() -> Result<(), Box<dyn Error>> {
        let moved = json!({"id":"a","kind":"rename","path":"src/a.rs","before":"a.rs","after":"Rename a.rs to b.rs."});
        let qualified = json!({"id":"q","kind":"rename","path":"src/lib.rs","before":"m::Type::old","after":"m::Type::new"});
        for (rows, expected) in [
            (
                json!([{"id":"x","kind":"rename","path":"a.rs","before":"a.rs","after":"Rename a.rs"}]),
                json!({"reason":"x: cannot parse all file renames in a.rs"}),
            ),
            (
                json!([moved,{"id":"b","kind":"rename","path":"src/b.rs","before":"b.rs","after":"Rename b.rs to a.rs."}]),
                json!({"reason":"paths used in more than one file rename: src/a.rs, src/b.rs"}),
            ),
            (
                json!([{"id":"a","kind":"rename","path":"src/a.rs","before":"a.rs","after":"Rename a.rs to first.rs."},moved]),
                json!({"findings":[
                {"id":"a","moves":[{"old":"src/a.rs","new":"src/b.rs"}],"splits":[],"own_file_rename":false},
                {"id":"a","moves":[{"old":"src/a.rs","new":"src/b.rs"}],"splits":[],"own_file_rename":false}],
                "pairs":[]}),
            ),
            (
                json!([moved, qualified]),
                json!({"findings":[
                {"id":"a","moves":[{"old":"src/a.rs","new":"src/b.rs"}],"splits":[],"own_file_rename":false},
                {"id":"q","moves":[],"splits":[],"own_file_rename":false}],
                "pairs":[{"qualifier":["m"],"parent":"Type","old":"old","new":"new"}]}),
            ),
            (
                json!([qualified,{"id":"s","kind":"restructure","path":"src/lib.rs","before":"","after":"Move the function into child.rs."}]),
                json!({"findings":[{"id":"q","moves":[],"splits":[],"own_file_rename":true},
                {"id":"s","moves":[],"splits":["src/child.rs"],"own_file_rename":false}],"pairs":[]}),
            ),
        ] {
            assert_eq!(
                finding_renames(&json!([rows]).to_string())?,
                expected,
                "{rows}"
            );
        }
        Ok(())
    }

    #[test]
    fn fold_family_sources() -> Result<(), Box<dyn Error>> {
        let folder = test_process::private_directory("ticket-fold-");
        let repo = folder.path();
        git(repo, &["init", "-q", "--object-format=sha1"])?;
        fs::create_dir_all(repo.join("docs/style"))?;
        fs::write(
            repo.join("docs/style/move.md"),
            "---\ntier: D\nfamily: modules\ninput_scope: file\n---\nMove tests.\n",
        )?;
        fs::create_dir(repo.join("src"))?;
        fs::write(
            repo.join("src/mod.rs"),
            "mod bin; #[cfg(test)] mod shared_tests;",
        )?;
        fs::write(
            repo.join("src/bin.rs"),
            b"// \xff\r\n#[cfg(test)] #[path=\"shared_tests.rs\"] mod shared;\r\n\
            #[cfg(test)] #[path=\"only_tests.rs\"] mod r#type;\r\n\
            #[cfg(test)] #[path=\"folder_tests.rs\"] mod folder;",
        )?;
        fs::create_dir(repo.join("src/folder_tests.rs"))?;
        fs::write(repo.join("src/folder_tests.rs/child.rs"), "")?;
        fs::write(repo.join("src/shared_tests.rs"), "")?;
        fs::write(repo.join("src/only_tests.rs"), "")?;
        let anchor = commit(repo)?;
        let rule = "local:docs/style/move.md";
        let members = ["shared", "only", "folder"].map(|id| {
            json!({"id":id,"rule":rule,"path":format!("src/{id}_tests.rs"),
            "description":"Move to bin.rs.","filed":true,"pin":"pin","anchor":anchor})
        });
        let mut request = json!({"operation":"fold_members","members":members});
        let read = |input| {
            decide(
                &repo.join("unused"),
                repo,
                "checkpoint",
                checked_request(input)?,
            )
        };
        let catalog = read(request.clone())?;
        request["families"] = json!({(rule):"modules"});
        let supplied = read(request.clone())?;
        assert_eq!(catalog, supplied);
        assert_eq!(supplied["folds"][0]["members"], json!(["only"]));
        assert_eq!(supplied["folds"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            supplied["folds"][0]["text"],
            "Move the whole file src/only_tests.rs into the inline r#type module in src/bin.rs."
        );
        request["families"] = json!({(rule):null});
        assert_eq!(read(request)?, json!({"folds":[]}));

        fs::write(repo.join("src/x_tests.rs"), "")?;
        for (lib, main, sibling, target) in [
            (
                "#[cfg(any())] mod main;",
                "#[cfg(test)] mod x_tests; fn main() {}",
                "",
                "main.rs",
            ),
            ("#[cfg(test)] mod x_tests;", "", "fn café() {}", "lib.rs"),
        ] {
            fs::write(repo.join("src/lib.rs"), lib)?;
            fs::write(repo.join("src/main.rs"), main)?;
            fs::write(repo.join("src/mod.rs"), sibling)?;
            let request = json!({
                "operation":"fold_members","families":{(rule):"modules"},
                "members":[{"id":"x","rule":rule,"path":"src/x_tests.rs",
                    "description":format!("Move into {target}."),"filed":true,
                    "pin":"pin","anchor":commit(repo)?}]
            });
            assert_eq!(read(request)?, json!({"folds":[]}), "{target}");
        }

        fs::remove_file(repo.join("src/main.rs"))?;
        fs::remove_file(repo.join("src/mod.rs"))?;
        fs::write(
            repo.join("src/lib.rs"),
            "#[cfg(any())] mod lib; mod widget; #[cfg(test)] mod x_tests;",
        )?;
        fs::write(repo.join("src/widget.rs"), "")?;
        fs::create_dir_all(repo.join("src/lib/widget"))?;
        fs::write(repo.join("src/lib/widget.rs"), "#[cfg(test)] mod y_tests;")?;
        fs::write(repo.join("src/lib/widget/y_tests.rs"), "")?;
        let anchor = commit(repo)?;
        let members = [
            ("x", "src/x_tests.rs", "lib.rs"),
            ("y", "src/lib/widget/y_tests.rs", "widget.rs"),
        ]
        .map(|(id, path, target)| {
            json!({"id":id,"rule":rule,"path":path,"description":format!("Move into {target}."),
                "filed":true,"pin":"pin","anchor":anchor})
        });
        let reply = read(json!({
            "operation":"fold_members","families":{(rule):"modules"},"members":members
        }))?;
        assert_eq!(reply["folds"].as_array().map(Vec::len), Some(1));
        assert_eq!(reply["folds"][0]["members"], json!(["x"]));
        Ok(())
    }
}
