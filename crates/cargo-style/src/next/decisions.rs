//! Read decisions and their approval records.

use std::cell::OnceCell;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::btree_map::Entry;
use std::ffi::OsStr;
use std::io;
use std::io::ErrorKind;
use std::io::Seek as _;
use std::io::Write as _;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;
use std::rc::Rc;
use std::rc::Weak;

use serde::Deserialize;
use serde::Serialize;
use sha2::Digest;
use sha2::Sha256;

use super::constants::GENERATED_END;
use super::constants::GENERATED_START;
use super::constants::PARENT_LINE;
use super::decision_staff::DecisionStaff;
use super::decision_staff::MemberKind;
use super::decision_staff::Parent;
use super::state::NextState;
use super::state::ProposalsFolder;
use crate::declaration_reading::Answer;
use crate::fact_store::CachedFact;
use crate::finding_source;
use crate::finding_source::FindingSource;
use crate::git_objects;
use crate::outside_reads;
use crate::outside_reads::Links;
use crate::outside_reads::ObservedInputs;
use crate::outside_reads::PathKind;
use crate::queue::proposal_header::ProposalHeader;
use crate::queue::proposals::Proposal;
use crate::queue::proposals::ProposalSource;
use crate::queue::proposals::SuppliedProposal;
use crate::queue::request::QueueError;
use crate::rule_snapshot;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::sites;
use crate::sites::Catalog;
use crate::stage_times;
use crate::stage_times::Miss;
use crate::stage_times::Reuse;
use crate::stage_times::Stage;
use crate::support::digest_encoding;
use crate::tip_reads;

pub(super) struct DecisionFiles {
    documents:           DecisionDocuments,
    pub(super) approved: Vec<ApprovedDecision>,
}

enum DecisionDocuments {
    Files(FileDocuments),
    /// The production adapter supplies each decision. A saved file is not live.
    Supplied(HashMap<PathBuf, DecisionDocument>),
}

#[derive(Default)]
struct FileDocuments {
    observations: Rc<RefCell<ObservedInputs>>,
    files:        BTreeMap<PathBuf, ReadDecision>,
    stores:       Vec<StoreRoot>,
}

#[derive(Default)]
struct StoreScan {
    documents: FileDocuments,
    paths:     BTreeSet<PathBuf>,
    approved:  Vec<ApprovedDecision>,
}

struct ReadDecision {
    content:       DecisionContent,
    scanned_store: Option<usize>,
}

#[derive(PartialEq, Eq, Serialize)]
pub(super) struct DecisionRead {
    path:       String,
    sha256:     String,
    store:      Option<String>,
    production: Option<String>,
    source:     DecisionReadSource,
}

#[derive(PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum DecisionReadSource {
    Scan,
    Direct,
}

#[derive(Deserialize, Serialize)]
pub(super) struct DecisionDocument {
    production:    String,
    proposer:      String,
    date:          String,
    rule:          String,
    open:          bool,
    open_decision: bool,
    answer:        Answer,
    body:          bool,
    parent:        String,
}

#[derive(Deserialize, Serialize)]
struct DecisionContent {
    document: DecisionText,
    sha256:   String,
}

#[derive(Deserialize, Serialize)]
enum DecisionText {
    Parsed(DecisionDocument),
    InvalidUtf8,
}

impl DecisionContent {
    fn parse(bytes: Vec<u8>) -> Self {
        let sha256 = digest_encoding::hexadecimal(&Sha256::digest(&bytes));
        let document = String::from_utf8(bytes).map_or(DecisionText::InvalidUtf8, |text| {
            DecisionText::Parsed(DecisionDocument::parse(&Proposal::File(text)))
        });
        Self { document, sha256 }
    }
}

// The queue runs on the selection thread. A retry can keep observations from a dropped
// attempt because each use checks the current stamp.
thread_local! {
    static DECISION_SCAN: RefCell<Weak<RefCell<ObservedInputs>>> = const { RefCell::new(Weak::new()) };
}

impl ProposalSource {
    pub(crate) fn proposal_open(&self, path: &Path) -> io::Result<bool> {
        if matches!(self, Self::Files)
            && let Some(scan) = DECISION_SCAN.with_borrow(Weak::upgrade)
        {
            #[cfg(test)]
            outside_reads::HELD_CHECKS.set(outside_reads::HELD_CHECKS.get() + 1);
            let content = scan
                .borrow_mut()
                .file("decision", path, DecisionContent::parse)?;
            return match content.document {
                DecisionText::Parsed(document) => Ok(document.open()),
                DecisionText::InvalidUtf8 => Err(ErrorKind::InvalidData.into()),
            };
        }
        Ok(self.read(path)?.header().values("status") == ["open"])
    }
}

pub(super) enum DecisionPreflight<'a> {
    Ready(&'a str),
    MissingBody,
    MissingParent,
    MissingBodyAndParent,
}

impl DecisionPreflight<'_> {
    pub(super) const fn follow_refusal(&self) -> &'static str {
        match self {
            Self::MissingBody | Self::MissingBodyAndParent => "missing generated decision body",
            Self::MissingParent => "no Parent line",
            Self::Ready(_) => "",
        }
    }

    pub(super) const fn refresh_refusal(&self) -> &'static str {
        match self {
            Self::MissingParent | Self::MissingBodyAndParent => "no Parent line",
            Self::MissingBody => "missing generated decision body",
            Self::Ready(_) => "",
        }
    }
}

#[derive(Clone)]
pub(super) struct ApprovedDecision {
    pub(super) path:   PathBuf,
    pub(super) family: Family,
    pub(super) rule:   String,
    date:              String,
}

struct DecisionStore<'a> {
    owner:    String,
    staff:    DecisionStaff,
    folders:  BTreeMap<String, BTreeSet<PathBuf>>,
    catalog:  &'a Catalog,
    families: &'a [Family],
}

#[derive(Clone, Copy)]
enum ArchiveSearch {
    Direct,
    Recursive,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StoreLocation {
    Current,
    Former,
}

struct StoreRoot {
    path:       PathBuf,
    production: Option<PathBuf>,
    location:   StoreLocation,
}

impl<'a> DecisionStore<'a> {
    fn read(
        state: &'a NextState,
        catalog: &'a Catalog,
        families: &'a [Family],
        source: &mut FindingSource<'_>,
        observations: &mut ObservedInputs,
    ) -> Result<Self, QueueError> {
        let staff = DecisionStaff::read()?;
        let owner = decision_owner(&staff, state).to_owned();
        let mut folders = registered_folders(observations);
        let mut histories = DocumentHistories::new();
        for production in staff.productions() {
            let Some(doc) = &production.doc else { continue };
            if machine() == doc.machine {
                folders
                    .entry(production.id.clone())
                    .or_default()
                    .extend(document_folders(
                        &doc.path,
                        source,
                        observations,
                        &mut histories,
                    ));
            }
        }
        Ok(Self {
            owner,
            staff,
            folders,
            catalog,
            families,
        })
    }

    fn decisions(
        &self,
        configured: &Path,
        observations: Rc<RefCell<ObservedInputs>>,
    ) -> DecisionFiles {
        let mut current = BTreeSet::from([canonical_folder(configured.to_owned())]);
        current.extend(self.folders.get(&self.owner).into_iter().flatten().cloned());
        let mut scan = StoreScan::default();
        scan.documents.observations = observations;
        for folder in &current {
            self.read_store(folder, &self.owner, StoreLocation::Current, &mut scan);
        }
        if self.staff.has_unit(&self.owner) {
            for (owner, folders) in self
                .folders
                .iter()
                .filter(|(owner, _)| *owner != &self.owner)
            {
                for folder in folders.difference(&current) {
                    self.read_store(folder, owner, StoreLocation::Former, &mut scan);
                }
            }
        }
        DecisionFiles::new(DecisionDocuments::Files(scan.documents), scan.approved)
    }

    fn read_store(
        &self,
        folder: &Path,
        owner: &str,
        location: StoreLocation,
        scan: &mut StoreScan,
    ) {
        let store = scan.documents.stores.len();
        scan.documents.stores.push(StoreRoot {
            path: folder.to_owned(),
            production: self
                .staff
                .member(owner)
                .and_then(|row| row.doc.as_ref())
                .map(|doc| doc.path.clone()),
            location,
        });
        self.read_folder(folder, ArchiveSearch::Direct, store, scan);
        for archive in archives(folder) {
            self.read_folder(&archive, ArchiveSearch::Recursive, store, scan);
        }
    }

    fn read_folder(
        &self,
        folder: &Path,
        search: ArchiveSearch,
        store: usize,
        scan: &mut StoreScan,
    ) {
        let Ok(entries) = scan.documents.observations.borrow_mut().folder(folder) else {
            return;
        };
        for entry in entries {
            let path = entry.path;
            if matches!(search, ArchiveSearch::Recursive) && entry.kind == PathKind::Folder {
                self.read_folder(&path, search, store, scan);
                continue;
            }
            self.read_decision(&path, store, scan);
        }
    }

    fn read_decision(&self, path: &Path, store: usize, scan: &mut StoreScan) {
        let location = scan.documents.stores[store].location;
        if path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().ends_with(b".md"))
            && !scan.paths.contains(path)
            && outside_reads::is_file(path)
            && scan.paths.insert(path.to_owned())
            && let Some(doc) = scan.documents.read(path, Some(store))
            && let Some(decision) = doc.approved_decision(path, self.catalog, self.families)
            && self.owns_proposal(doc, path, location)
        {
            scan.approved.push(decision);
        }
    }

    fn owns_proposal(&self, doc: &DecisionDocument, path: &Path, location: StoreLocation) -> bool {
        let owner = doc.production.as_str();
        if !owner.is_empty() {
            return location == StoreLocation::Current && owner == self.owner;
        }
        let proposer = doc.proposer.as_str();
        if proposer.is_empty() {
            return location == StoreLocation::Current;
        }
        match self.staff.member(proposer) {
            Some(row) if row.kind == MemberKind::Unit => {
                row.parent.is(&self.owner)
                    || location == StoreLocation::Current && self.is_only_owner(path)
            },
            member => {
                location == StoreLocation::Current
                    && member.map_or(proposer, |row| row.id.as_str()) == self.owner
            },
        }
    }

    fn is_only_owner(&self, path: &Path) -> bool {
        let mut owners = self
            .folders
            .iter()
            .filter(|(_, roots)| roots.iter().any(|root| holds(root, path)));
        owners.next().is_some_and(|(owner, _)| owner == &self.owner) && owners.next().is_none()
    }
}

impl DecisionFiles {
    fn new(documents: DecisionDocuments, mut approved: Vec<ApprovedDecision>) -> Self {
        if let DecisionDocuments::Files(files) = &documents {
            let _ = DECISION_SCAN.replace(Rc::downgrade(&files.observations));
        }
        approved.sort_by(|left, right| {
            (&left.date, left.path.file_name(), &left.path).cmp(&(
                &right.date,
                right.path.file_name(),
                &right.path,
            ))
        });
        Self {
            documents,
            approved,
        }
    }

    pub(super) fn read(
        state: &NextState,
        catalog: &Catalog,
        source: &mut FindingSource<'_>,
    ) -> Result<Self, QueueError> {
        if let ProposalSource::Supplied(proposals) = &state.queue.proposals {
            return Self::supplied(proposals, state, catalog);
        }
        let observations = Rc::clone(&source.observations);
        match &state.proposals_folder {
            ProposalsFolder::Configured(folder) if !folder.as_os_str().is_empty() => {
                let store = DecisionStore::read(
                    state,
                    catalog,
                    &state.queue.families,
                    source,
                    &mut observations.borrow_mut(),
                )?;
                Ok(store.decisions(folder, observations))
            },
            _ => Ok(Self::new(
                DecisionDocuments::Files(FileDocuments {
                    observations,
                    ..FileDocuments::default()
                }),
                Vec::new(),
            )),
        }
    }

    fn supplied(
        proposals: &HashMap<PathBuf, SuppliedProposal>,
        state: &NextState,
        catalog: &Catalog,
    ) -> Result<Self, QueueError> {
        let staff = DecisionStaff::read()?;
        let owner = decision_owner(&staff, state);
        let documents: HashMap<_, _> = proposals
            .iter()
            .map(|(path, proposal)| {
                let document = DecisionDocument::parse(&Proposal::Supplied(proposal.clone()));
                (path.clone(), document)
            })
            .collect();
        let approved = documents
            .iter()
            .filter(|(_, document)| document.production == owner)
            .filter_map(|(path, document)| {
                document.approved_decision(path, catalog, &state.queue.families)
            })
            .collect();
        Ok(Self::new(DecisionDocuments::Supplied(documents), approved))
    }

    pub(super) fn document(&mut self, path: &Path) -> Option<&DecisionDocument> {
        match &mut self.documents {
            DecisionDocuments::Files(files) => files.read(path, None),
            DecisionDocuments::Supplied(documents) => documents.get(path),
        }
    }

    /// The files that this read opened. The adapter checks the proposals that it supplied.
    pub(super) fn into_reads(self) -> Result<Vec<DecisionRead>, QueueError> {
        match self.documents {
            DecisionDocuments::Files(files) => files.into_reads(),
            DecisionDocuments::Supplied(_) => Ok(Vec::new()),
        }
    }
}

impl FileDocuments {
    fn read(&mut self, path: &Path, scanned_store: Option<usize>) -> Option<&DecisionDocument> {
        let read = match self.files.entry(path.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let content = self
                    .observations
                    .borrow_mut()
                    .file("decision", path, DecisionContent::parse)
                    .ok()?;
                entry.insert(ReadDecision {
                    content,
                    scanned_store,
                })
            },
        };
        match &read.content.document {
            DecisionText::Parsed(document) => Some(document),
            DecisionText::InvalidUtf8 => None,
        }
    }

    fn into_reads(self) -> Result<Vec<DecisionRead>, QueueError> {
        let mut reads = BTreeMap::new();
        for (path, file) in self.files {
            let path = read_path(&path)?;
            let (store, source) = match file.scanned_store {
                Some(index) => (self.stores.get(index), DecisionReadSource::Scan),
                None => (
                    self.stores
                        .iter()
                        .find(|root| holds(&root.path, Path::new(&path))),
                    DecisionReadSource::Direct,
                ),
            };
            let read = DecisionRead {
                path: path.clone(),
                sha256: file.content.sha256,
                store: store.map(|root| read_path(&root.path)).transpose()?,
                production: store
                    .and_then(|root| root.production.as_deref())
                    .map(read_path)
                    .transpose()?,
                source,
            };
            match reads.entry(path) {
                Entry::Occupied(mut entry) => {
                    let previous: &DecisionRead = entry.get();
                    if previous.sha256 != read.sha256
                        || previous.source == read.source && previous != &read
                    {
                        return Err(QueueError::DecisionReadConflict(entry.key().to_owned()));
                    }
                    if previous.source == DecisionReadSource::Direct
                        && read.source == DecisionReadSource::Scan
                    {
                        let _ = entry.insert(read);
                    }
                },
                Entry::Vacant(entry) => {
                    let _ = entry.insert(read);
                },
            }
        }
        Ok(reads.into_values().collect())
    }
}

fn read_path(path: &Path) -> Result<String, QueueError> {
    let absolute = std::path::absolute(path)?;
    let mut normalized = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::ParentDir => {
                let _ = normalized.pop();
            },
            _ => normalized.push(part),
        }
    }
    normalized
        .into_os_string()
        .into_string()
        .map_err(|path| QueueError::DecisionPathEncoding(PathBuf::from(path)))
}

impl DecisionDocument {
    fn parse(proposal: &Proposal) -> Self {
        let header = proposal.header();
        let text = proposal.text();
        let parent = text
            .lines()
            .find_map(|line| {
                line.strip_prefix(PARENT_LINE)
                    .filter(|parent| !parent.is_empty())
            })
            .unwrap_or_default();
        Self {
            production:    header.value("production_id").to_owned(),
            proposer:      header.value("proposed_by").to_owned(),
            date:          header.value("date_created").to_owned(),
            rule:          header.value("style_rule").to_owned(),
            open:          header.values("status") == ["open"],
            open_decision: is_open_decision(&header),
            answer:        if is_approved(&header) {
                Answer::Approved
            } else {
                Answer::Unanswered
            },
            body:          text
                .find(GENERATED_START)
                .zip(text.find(GENERATED_END))
                .is_some_and(|(start, end)| start <= end),
            parent:        parent.to_owned(),
        }
    }

    fn approved_decision(
        &self,
        path: &Path,
        catalog: &Catalog,
        families: &[Family],
    ) -> Option<ApprovedDecision> {
        if !self.open_decision || !self.approved() {
            return None;
        }
        let rule = self.rule();
        let definition = catalog.rule(rule_snapshot::base_rule(rule)).ok()?;
        let RuleFamily::Known(family) = definition.policy.family else {
            return None;
        };
        families.contains(&family).then(|| ApprovedDecision {
            path: path.to_owned(),
            family,
            rule: rule.to_owned(),
            date: self.date.clone(),
        })
    }

    pub(super) const fn approved(&self) -> bool { matches!(self.answer, Answer::Approved) }

    pub(super) const fn observed_answer(&self) -> Answer { self.answer }

    pub(super) const fn open(&self) -> bool { self.open }

    pub(super) const fn open_decision(&self) -> bool { self.open_decision }

    pub(super) fn rule(&self) -> &str { &self.rule }

    pub(super) fn preflight(&self) -> DecisionPreflight<'_> {
        let body = self.body;
        let parent = (!self.parent.is_empty()).then_some(self.parent.as_str());
        match (body, parent) {
            (true, Some(parent)) => DecisionPreflight::Ready(parent),
            (false, Some(_)) => DecisionPreflight::MissingBody,
            (true, None) => DecisionPreflight::MissingParent,
            (false, None) => DecisionPreflight::MissingBodyAndParent,
        }
    }
}

fn decision_owner<'a>(staff: &'a DecisionStaff, state: &'a NextState) -> &'a str {
    match staff
        .member(&state.queue.unit.staff_id)
        .map(|unit| &unit.parent)
    {
        Some(Parent::ReportsTo(parent)) => parent.as_str(),
        _ => state.production_id.as_str(),
    }
}

fn is_open_decision(header: &ProposalHeader<'_>) -> bool {
    header.value("status") == "open"
        && ["proposal", "style"]
            .iter()
            .all(|tag| header.values("tags").contains(tag))
        && ["style_rule", "style_crate", "style_rule_blob"]
            .iter()
            .all(|key| !header.value(key).is_empty())
}

fn is_approved(header: &ProposalHeader<'_>) -> bool {
    !header.value("unit").is_empty() && header.value("style_answer") != "declined"
}

fn registered_folders(observations: &mut ObservedInputs) -> BTreeMap<String, BTreeSet<PathBuf>> {
    let root = outside_reads::var_os("SHOWRUNNER_STATE_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| outside_reads::home_dir().map(|home| home.join(".local/state/showrunner")));
    let Some(root) = root else {
        return BTreeMap::new();
    };
    let Ok(entries) = observations.folder(&root.join("review-folders")) else {
        return BTreeMap::new();
    };
    entries
        .into_iter()
        .filter_map(|entry| {
            let owner = entry.name.into_string().ok()?;
            let folders = observations
                .file("registry", &entry.path.join("proposal.json"), |bytes| {
                    serde_json::from_slice::<Vec<PathBuf>>(&bytes).ok()
                })
                .ok()??;
            Some((owner, folders.into_iter().map(canonical_folder).collect()))
        })
        .collect()
}

fn archives(folder: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    std::iter::once(folder.join("archive"))
        .chain(folder.parent().map(|parent| parent.join("archive")))
}

fn holds(folder: &Path, path: &Path) -> bool {
    path.parent() == Some(folder) || archives(folder).any(|archive| path.starts_with(archive))
}

fn canonical_folder(folder: PathBuf) -> PathBuf {
    outside_reads::canonicalize(&folder).unwrap_or(folder)
}

fn document_folders(
    doc: &Path,
    source: &mut FindingSource<'_>,
    observations: &mut ObservedInputs,
    histories: &mut DocumentHistories,
) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    if let Ok(Some(path)) = observations.file("production", doc, |bytes| {
        std::str::from_utf8(&bytes)
            .ok()?
            .lines()
            .find_map(document_path)
            .map(str::to_owned)
    }) {
        let _ = paths.insert(path);
    }
    if let (Some(parent), Some(name)) = (doc.parent(), doc.file_name()) {
        paths.extend(document_history_paths(doc, parent, name, source, histories));
    }
    let root = OnceCell::new();
    paths
        .into_iter()
        .filter_map(|value| {
            let path = if let Some(tail) = value.strip_prefix("~/") {
                outside_reads::home_dir()?.join(tail)
            } else {
                PathBuf::from(value)
            };
            let folder = if path.is_absolute() {
                path
            } else {
                root.get_or_init(|| document_root(doc)).as_ref()?.join(path)
            };
            Some(canonical_folder(folder))
        })
        .collect()
}

/// Read the proposal paths in the document history under the current request.
fn document_history_paths(
    doc: &Path,
    parent: &Path,
    name: &OsStr,
    source: &mut FindingSource<'_>,
    histories: &mut DocumentHistories,
) -> BTreeSet<String> {
    let document = doc.to_string_lossy();
    let stable = finding_source::history_is_stable(parent);
    let inputs = HistoryInputs::read(parent, stable);
    // When PinnedHistory::commits match, a hit uses the first settings read in this request.
    if let Some(inputs) = &inputs
        && let Some(pinned) = histories.get(&inputs.repository)
        && pinned.commits == inputs.commits
        && let Ok(paths) = pinned.lookup(source, &document)
    {
        Reuse::DocumentHistory.hit();
        return paths;
    }
    let history = HistorySnapshot::read(parent, inputs, histories);
    match &history {
        HistorySnapshot::Pinned(pinned) => match pinned.lookup(source, &document) {
            Ok(paths) => {
                Reuse::DocumentHistory.hit();
                return paths;
            },
            Err(reason) => Reuse::DocumentHistory.miss(reason),
        },
        HistorySnapshot::Unkeyed => Reuse::DocumentHistory.miss(Miss::Unkeyed),
    }
    let Ok((output, history)) = history.read_log(parent, name) else {
        tip_reads::outside();
        return BTreeSet::new();
    };
    if !output.status.success() {
        if matches!(history, HistorySnapshot::Pinned(_)) {
            tip_reads::outside();
        }
        return BTreeSet::new();
    }
    let Ok(text) = std::str::from_utf8(&output.stdout) else {
        tip_reads::outside();
        return BTreeSet::new();
    };
    let paths: BTreeSet<String> = text
        .lines()
        .filter_map(|line| line.strip_prefix(['+', '-']).and_then(document_path))
        .map(str::to_owned)
        .collect();
    // HistorySnapshot::read checks the patch inputs again. It cannot detect an attributes
    // edit that reverts during the log read.
    if let HistorySnapshot::Pinned(pinned) = &history
        && HistorySnapshot::read(
            parent,
            HistoryInputs::read(parent, finding_source::history_is_stable(parent)),
            histories,
        ) == history
    {
        if let Ok(encoded) = serde_json::to_string(&paths) {
            source.store_document_history(&document, &pinned.key, &encoded);
        }
    } else if matches!(history, HistorySnapshot::Pinned(_)) || !stable {
        tip_reads::outside();
    }
    paths
}

type DocumentHistories = HashMap<(PathBuf, PathBuf), Rc<PinnedHistory>>;

struct HistoryInputs {
    repository: (PathBuf, PathBuf),
    commits:    Vec<u8>,
}

/// The commit IDs and patch inputs of one proposal history read.
#[derive(PartialEq, Eq)]
enum HistorySnapshot {
    Pinned(Rc<PinnedHistory>),
    Unkeyed,
}

#[derive(PartialEq, Eq)]
struct PinnedHistory {
    commits: Vec<u8>,
    key:     String,
}

impl PinnedHistory {
    fn lookup(
        &self,
        source: &mut FindingSource<'_>,
        document: &str,
    ) -> Result<BTreeSet<String>, Miss> {
        match source.cached_document_history(document, &self.key) {
            CachedFact::Found(stored) => {
                serde_json::from_str(&stored).map_err(|_| Miss::InvalidData)
            },
            CachedFact::Missing => Err(Miss::NoEntry),
            CachedFact::Unavailable => Err(Miss::Unavailable),
        }
    }

    fn start_log(&self, command: &mut Command, name: &OsStr) -> io::Result<Child> {
        let mut input = tempfile::tempfile()?;
        input.write_all(&self.commits)?;
        input.rewind()?;
        command
            .arg("--stdin")
            .arg("--")
            .arg(name)
            .stdin(input)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    }
}

impl HistorySnapshot {
    fn read(
        parent: &Path,
        inputs: Option<HistoryInputs>,
        histories: &mut DocumentHistories,
    ) -> Self {
        let Some(inputs) = inputs else {
            return Self::Unkeyed;
        };
        let (root, info) = &inputs.repository;
        let mut digest = Sha256::new();
        sites::update_part(&mut digest, &inputs.commits);
        if history_patch_inputs(parent, root, info, &mut digest).is_none() {
            let _ = histories.remove(&inputs.repository);
            return Self::Unkeyed;
        }
        let pinned = Rc::new(PinnedHistory {
            commits: inputs.commits,
            key:     digest_encoding::hexadecimal(&digest.finalize()),
        });
        let _ = histories.insert(inputs.repository, Rc::clone(&pinned));
        Self::Pinned(pinned)
    }

    fn read_log(self, parent: &Path, name: &OsStr) -> io::Result<(Output, Self)> {
        let log = || {
            let mut command = Command::new("git");
            let _ = command.arg("-C").arg(parent).args([
                "--literal-pathspecs",
                "log",
                "--follow",
                "--format=",
                "--no-ext-diff",
                "--no-textconv",
                "-p",
            ]);
            command
        };
        let unkeyed_log = || {
            git_objects::recorded_output(log().arg("--all").arg("--").arg(name))
                .map(|output| (output, Self::Unkeyed))
        };
        stage_times::during!(Stage::Git, || match self {
            Self::Pinned(pinned) => pinned.start_log(&mut log(), name).map_or_else(
                |_| {
                    tip_reads::outside();
                    unkeyed_log()
                },
                |child| {
                    child
                        .wait_with_output()
                        .map(|output| (output, Self::Pinned(pinned)))
                },
            ),
            Self::Unkeyed => unkeyed_log(),
        })
    }
}

impl HistoryInputs {
    fn read(parent: &Path, stable: bool) -> Option<Self> {
        if !stable
            || outside_reads::var_os("GIT_ATTR_SOURCE").is_some()
            || outside_reads::var_os("GIT_CONFIG").is_some()
        {
            return None;
        }
        // Use the log's ref expansion, including detached heads and peeled tags.
        let ids = history_git(parent, &["rev-list", "--all", "--no-walk=unsorted"])?;
        if ids.is_empty()
            || std::str::from_utf8(&ids)
                .ok()?
                .lines()
                .any(|id| gix::ObjectId::from_hex(id.as_bytes()).is_err())
        {
            return None;
        }
        let paths = history_git(
            parent,
            &[
                "rev-parse",
                "--show-toplevel",
                "--path-format=absolute",
                "--git-path",
                "info/attributes",
            ],
        )?;
        let (root, info) = git_output_path(&paths)?.split_once('\n')?;
        if info.contains('\n') {
            return None;
        }
        let root = outside_reads::canonicalize(Path::new(root)).ok()?;
        Some(Self {
            repository: (root, PathBuf::from(info)),
            commits:    ids,
        })
    }
}

fn history_patch_inputs(
    parent: &Path,
    root: &Path,
    info: &Path,
    digest: &mut Sha256,
) -> Option<()> {
    // Retain the settings that the history log uses and read the files they name.
    let config = history_git(parent, &["config", "--null", "--list", "--includes"])?;
    if config
        .split(|byte| *byte == 0)
        .any(|row| row.starts_with(b"attr.tree\n"))
    {
        return None;
    }
    sites::update_part(digest, &config);
    if let Some(value) = outside_reads::var_os("GIT_DIFF_OPTS") {
        sites::update_part(digest, value.as_encoded_bytes());
    }
    history_file(digest, info)?;
    for name in ["GIT_ATTR_SYSTEM", "GIT_ATTR_GLOBAL"] {
        let path = history_git(parent, &["var", name])?;
        if !path.is_empty() {
            history_file(digest, &root.join(git_output_path(&path)?))?;
        }
        sites::update_part(digest, &path);
    }
    for row in config.split(|byte| *byte == 0) {
        if row.starts_with(b"diff.orderfile\n") {
            let order = history_git(parent, &["config", "--path", "--get", "diff.orderFile"])?;
            history_file(digest, &root.join(git_output_path(&order)?))?;
            break;
        }
    }
    history_worktree_attributes(root, digest)
}

fn history_worktree_attributes(root: &Path, digest: &mut Sha256) -> Option<()> {
    let attributes = ":(glob)**/.gitattributes";
    let paths = history_git(
        root,
        &[
            "ls-files", "--cached", "--stage", "--others", "-t", "-z", "--", attributes,
        ],
    )?;
    sites::update_part(digest, &paths);
    for path in paths
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        // Git marks untracked paths with "? ". Index entries include the stage before a tab.
        let row = std::str::from_utf8(path).ok()?;
        let path = row
            .strip_prefix("? ")
            .or_else(|| row.split_once('\t').map(|(_, path)| path))?;
        history_file(digest, &root.join(path))?;
    }
    Some(())
}

fn history_file(digest: &mut Sha256, path: &Path) -> Option<()> {
    sites::update_part(digest, path.as_os_str().as_encoded_bytes());
    match outside_reads::path_kind(path, Links::Follow) {
        PathKind::File | PathKind::Absent => {},
        PathKind::Folder | PathKind::Link | PathKind::Other => return None,
    }
    match outside_reads::read(path) {
        Ok(bytes) => {
            sites::update_part(digest, b"file");
            sites::update_part(digest, &bytes);
        },
        Err(error) if error.kind() == ErrorKind::NotFound => sites::update_part(digest, b"absent"),
        Err(_) => return None,
    }
    Some(())
}

fn git_output_path(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes).ok()?.strip_suffix('\n')
}

fn history_git(parent: &Path, arguments: &[&str]) -> Option<Vec<u8>> {
    let output =
        git_objects::recorded_output(Command::new("git").arg("-C").arg(parent).args(arguments))
            .ok()?;
    output.status.success().then_some(output.stdout)
}

fn document_path(line: &str) -> Option<&str> {
    let value = line.strip_prefix("- **Proposals:**")?.trim();
    let value = value
        .split_once('`')
        .and_then(|(_, tail)| tail.split_once('`'))
        .filter(|(quoted, _)| !quoted.is_empty())
        .map_or_else(
            || value.split(" — ").next().unwrap_or_default().trim(),
            |(quoted, _)| quoted,
        );
    (!value.is_empty()).then_some(value)
}

fn document_root(doc: &Path) -> Option<PathBuf> {
    let parent = doc.parent()?;
    if let Ok(parent) = outside_reads::canonicalize(parent)
        && outside_reads::is_dir(&parent)
        && let Some(checkout) = parent.ancestors().find(|path| {
            outside_reads::path_kind(&path.join(".git"), Links::NoFollow) != PathKind::Absent
        })
    {
        return Some(checkout.to_owned());
    }
    doc.ancestors().take(4).last().map(Path::to_owned)
}

const fn machine() -> &'static str {
    if cfg!(target_os = "macos") {
        "mac"
    } else {
        "natedev"
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::read_path;
    use crate::queue::request::QueueError;

    #[test]
    fn decision_read_paths_normalize_without_accessing_files() -> Result<(), QueueError> {
        assert_eq!(
            read_path(Path::new("/unused/../archive-link//./decision.md"))?,
            "/archive-link/decision.md"
        );
        assert_eq!(
            read_path(Path::new("unused/../decision.md"))?,
            read_path(Path::new("decision.md"))?
        );
        Ok(())
    }
}
