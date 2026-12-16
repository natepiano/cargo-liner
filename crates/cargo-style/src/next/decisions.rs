//! Read decisions and their approval records.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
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
use crate::facts;
use crate::finding_source;
use crate::finding_source::FindingSource;
use crate::git_objects;
use crate::outside_reads;
use crate::outside_reads::Links;
use crate::outside_reads::PathKind;
use crate::queue::proposal_header::ProposalHeader;
use crate::queue::request::QueueError;
use crate::rule_snapshot;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::sites;
use crate::sites::Catalog;
use crate::stage_times;
use crate::stage_times::Stage;

#[derive(Default)]
pub(super) struct DecisionFiles {
    files:               BTreeMap<PathBuf, ReadDecision>,
    stores:              Vec<StoreRoot>,
    pub(super) approved: Vec<ApprovedDecision>,
}

struct ReadDecision {
    document:      Option<DecisionDocument>,
    sha256:        String,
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

pub(super) struct DecisionDocument {
    text: String,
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
    ) -> Result<Self, QueueError> {
        let staff = DecisionStaff::read()?;
        let owner = match staff
            .member(&state.queue.unit.staff_id)
            .map(|unit| &unit.parent)
        {
            Some(Parent::ReportsTo(parent)) => parent.as_str(),
            _ => state.production_id.as_str(),
        };
        let owner = owner.to_owned();
        let mut folders = registered_folders();
        for production in staff.productions() {
            let Some(doc) = &production.doc else { continue };
            if machine() == doc.machine {
                folders
                    .entry(production.id.clone())
                    .or_default()
                    .extend(document_folders(&doc.path, source));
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

    fn decisions(&self, configured: &Path) -> DecisionFiles {
        let mut current = BTreeSet::from([canonical_folder(configured.to_owned())]);
        current.extend(self.folders.get(&self.owner).into_iter().flatten().cloned());
        let mut files = DecisionFiles::default();
        let mut paths = BTreeSet::new();
        for folder in &current {
            self.read_store(
                folder,
                &self.owner,
                StoreLocation::Current,
                &mut paths,
                &mut files,
            );
        }
        if self.staff.has_unit(&self.owner) {
            for (owner, folders) in self
                .folders
                .iter()
                .filter(|(owner, _)| *owner != &self.owner)
            {
                for folder in folders.difference(&current) {
                    self.read_store(folder, owner, StoreLocation::Former, &mut paths, &mut files);
                }
            }
        }
        files.approved.sort_by(|left, right| {
            (&left.date, left.path.file_name(), &left.path).cmp(&(
                &right.date,
                right.path.file_name(),
                &right.path,
            ))
        });
        files
    }

    fn read_store(
        &self,
        folder: &Path,
        owner: &str,
        location: StoreLocation,
        paths: &mut BTreeSet<PathBuf>,
        files: &mut DecisionFiles,
    ) {
        let store = files.stores.len();
        files.stores.push(StoreRoot {
            path: folder.to_owned(),
            production: self
                .staff
                .member(owner)
                .and_then(|row| row.doc.as_ref())
                .map(|doc| doc.path.clone()),
            location,
        });
        self.read_folder(folder, ArchiveSearch::Direct, store, paths, files);
        for archive in archives(folder) {
            self.read_folder(&archive, ArchiveSearch::Recursive, store, paths, files);
        }
    }

    fn read_folder(
        &self,
        folder: &Path,
        search: ArchiveSearch,
        store: usize,
        paths: &mut BTreeSet<PathBuf>,
        files: &mut DecisionFiles,
    ) {
        let Ok(entries) = outside_reads::read_dir(folder) else {
            return;
        };
        for entry in entries {
            let path = entry.path;
            if matches!(search, ArchiveSearch::Recursive) && entry.kind == PathKind::Folder {
                self.read_folder(&path, search, store, paths, files);
                continue;
            }
            self.read_decision(&path, store, paths, files);
        }
    }

    fn read_decision(
        &self,
        path: &Path,
        store: usize,
        paths: &mut BTreeSet<PathBuf>,
        files: &mut DecisionFiles,
    ) {
        let location = files.stores[store].location;
        if path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().ends_with(b".md"))
            && !paths.contains(path)
            && outside_reads::is_file(path)
            && paths.insert(path.to_owned())
            && let Some(doc) = files.read_document(path, Some(store))
            && let Some(decision) = self.approved_decision(doc, path, location)
        {
            files.approved.push(decision);
        }
    }

    fn approved_decision(
        &self,
        doc: &DecisionDocument,
        path: &Path,
        location: StoreLocation,
    ) -> Option<ApprovedDecision> {
        let header = doc.header();
        if !is_open_decision(&header) || !is_approved(&header) {
            return None;
        }
        let rule = header.value("style_rule");
        let definition = self.catalog.rule(rule_snapshot::base_rule(rule)).ok()?;
        let RuleFamily::Known(family) = definition.policy.family else {
            return None;
        };
        if !self.families.contains(&family) || !self.owns_proposal(&header, path, location) {
            return None;
        }
        Some(ApprovedDecision {
            path: path.to_owned(),
            family,
            rule: rule.to_owned(),
            date: header.value("date_created").to_owned(),
        })
    }

    fn owns_proposal(
        &self,
        header: &ProposalHeader<'_>,
        path: &Path,
        location: StoreLocation,
    ) -> bool {
        let owner = header.value("production_id");
        if !owner.is_empty() {
            return location == StoreLocation::Current && owner == self.owner;
        }
        let proposer = header.value("proposed_by");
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
    pub(super) fn read(
        state: &NextState,
        catalog: &Catalog,
        source: &mut FindingSource<'_>,
    ) -> Result<Self, QueueError> {
        match &state.proposals_folder {
            ProposalsFolder::Configured(folder) if !folder.as_os_str().is_empty() => Ok(
                DecisionStore::read(state, catalog, &state.queue.families, source)?
                    .decisions(folder),
            ),
            _ => Ok(Self::default()),
        }
    }

    pub(super) fn document(&mut self, path: &Path) -> Option<&DecisionDocument> {
        self.read_document(path, None)
    }

    fn read_document(
        &mut self,
        path: &Path,
        scanned_store: Option<usize>,
    ) -> Option<&DecisionDocument> {
        let read = match self.files.entry(path.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let bytes = outside_reads::read(path).ok()?;
                let sha256 = facts::hexadecimal(&Sha256::digest(&bytes));
                let document = String::from_utf8(bytes)
                    .ok()
                    .map(|text| DecisionDocument { text });
                entry.insert(ReadDecision {
                    document,
                    sha256,
                    scanned_store,
                })
            },
        };
        read.document.as_ref()
    }

    pub(super) fn into_reads(self) -> Result<Vec<DecisionRead>, QueueError> {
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
                sha256: file.sha256,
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
    fn header(&self) -> ProposalHeader<'_> { ProposalHeader::from(self.text.as_str()) }

    pub(super) fn approved(&self) -> bool { is_approved(&self.header()) }

    pub(super) fn observed_answer(&self) -> Answer {
        if self.approved() {
            Answer::Approved
        } else {
            Answer::Unanswered
        }
    }

    pub(super) fn open(&self) -> bool { self.header().values("status") == ["open"] }

    pub(super) fn open_decision(&self) -> bool { is_open_decision(&self.header()) }

    pub(super) fn rule(&self) -> &str { self.header().value("style_rule") }

    pub(super) fn preflight(&self) -> DecisionPreflight<'_> {
        let parent = self.text.lines().find_map(|line| {
            line.strip_prefix(PARENT_LINE)
                .filter(|parent| !parent.is_empty())
        });
        let body = self
            .text
            .find(GENERATED_START)
            .zip(self.text.find(GENERATED_END))
            .is_some_and(|(start, end)| start <= end);
        match (body, parent) {
            (true, Some(parent)) => DecisionPreflight::Ready(parent),
            (false, Some(_)) => DecisionPreflight::MissingBody,
            (true, None) => DecisionPreflight::MissingParent,
            (false, None) => DecisionPreflight::MissingBodyAndParent,
        }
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

fn registered_folders() -> BTreeMap<String, BTreeSet<PathBuf>> {
    let root = outside_reads::var_os("SHOWRUNNER_STATE_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| outside_reads::home_dir().map(|home| home.join(".local/state/showrunner")));
    let Some(root) = root else {
        return BTreeMap::new();
    };
    let Ok(entries) = outside_reads::read_dir(&root.join("review-folders")) else {
        return BTreeMap::new();
    };
    entries
        .into_iter()
        .filter_map(|entry| {
            let owner = entry.name.into_string().ok()?;
            let bytes = outside_reads::read(&entry.path.join("proposal.json")).ok()?;
            let folders: Vec<PathBuf> = serde_json::from_slice(&bytes).ok()?;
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

fn document_folders(doc: &Path, source: &mut FindingSource<'_>) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    if let Ok(text) = outside_reads::read_to_string(doc)
        && let Some(path) = text.lines().find_map(document_path)
    {
        let _ = paths.insert(path.to_owned());
    }
    if let (Some(parent), Some(name)) = (doc.parent(), doc.file_name()) {
        paths.extend(document_history_paths(doc, parent, name, source));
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
) -> BTreeSet<String> {
    let document = doc.to_string_lossy();
    let stable = finding_source::history_is_stable(parent);
    let history = HistorySnapshot::read(parent, stable);
    if let HistorySnapshot::Pinned(pinned) = &history
        && let CachedFact::Found(stored) = source.cached_document_history(&document, &pinned.key)
        && let Ok(paths) = serde_json::from_str::<BTreeSet<String>>(&stored)
    {
        return paths;
    }
    let Ok((output, history)) = history.read_log(parent, name) else {
        outside_reads::unrecordable();
        return BTreeSet::new();
    };
    if !output.status.success() {
        // The unkeyed log records its exit status so recall can check the failure again.
        if matches!(history, HistorySnapshot::Pinned(_)) {
            outside_reads::unrecordable();
        }
        return BTreeSet::new();
    }
    let Ok(text) = std::str::from_utf8(&output.stdout) else {
        outside_reads::unrecordable();
        return BTreeSet::new();
    };
    let paths: BTreeSet<String> = text
        .lines()
        .filter_map(|line| line.strip_prefix(['+', '-']).and_then(document_path))
        .map(str::to_owned)
        .collect();
    // This comparison cannot detect an attributes edit that reverts during the log read.
    if let HistorySnapshot::Pinned(pinned) = &history
        && HistorySnapshot::read(parent, finding_source::history_is_stable(parent)) == history
    {
        if let Ok(encoded) = serde_json::to_string(&paths) {
            source.store_document_history(&document, &pinned.key, &encoded);
        }
    } else if matches!(history, HistorySnapshot::Pinned(_)) || !stable {
        outside_reads::unrecordable();
    }
    paths
}

/// The commit IDs and patch inputs of one proposal history read.
#[derive(PartialEq, Eq)]
enum HistorySnapshot {
    Pinned(PinnedHistory),
    Unkeyed,
}

#[derive(PartialEq, Eq)]
struct PinnedHistory {
    commits: Vec<u8>,
    key:     String,
}

impl PinnedHistory {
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
    fn read(parent: &Path, stable: bool) -> Self {
        if stable {
            pinned_history(parent).map_or(Self::Unkeyed, Self::Pinned)
        } else {
            Self::Unkeyed
        }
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
                    outside_reads::unrecordable();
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

fn pinned_history(parent: &Path) -> Option<PinnedHistory> {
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
    let mut digest = Sha256::new();
    sites::update_part(&mut digest, &ids);
    history_patch_inputs(parent, &mut digest)?;
    Some(PinnedHistory {
        commits: ids,
        key:     facts::hexadecimal(&digest.finalize()),
    })
}

fn history_patch_inputs(parent: &Path, digest: &mut Sha256) -> Option<()> {
    if outside_reads::var_os("GIT_ATTR_SOURCE").is_some()
        || outside_reads::var_os("GIT_CONFIG").is_some()
    {
        return None;
    }
    // Retain the settings that Python's log uses and read the files they name.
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
    let root = history_git(parent, &["rev-parse", "--show-toplevel"])?;
    let root = git_output_path(&root)?;
    let root = Path::new(root);
    let info = history_git(
        parent,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "info/attributes",
        ],
    )?;
    history_file(digest, Path::new(git_output_path(&info)?))?;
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
    let staged = history_git(root, &["ls-files", "--stage", "-z", "--", attributes])?;
    sites::update_part(digest, &staged);
    let paths = history_git(
        root,
        &["ls-files", "--cached", "--others", "-z", "--", attributes],
    )?;
    for path in paths
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        let path = std::str::from_utf8(path).ok()?;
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
    use std::ffi::OsStr;
    use std::fs;
    use std::path::Path;

    use cargo_berth_test_support::fixture_tempdir;

    use super::document_history_paths;
    use super::read_path;
    use crate::finding_source::FindingSource;
    use crate::git_objects;
    use crate::outside_reads;
    use crate::outside_reads::ReadCheck;
    use crate::outside_reads::RecordedReads;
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

    #[test]
    fn document_history_records_a_failed_unkeyed_log() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = fixture_tempdir("cargo-style-document-history-");
        let repo = fixture.path();
        let _ = git_objects::read(repo, &["init", "--quiet", "--template="])?;
        let mut source = FindingSource::open(repo)?;
        let folder = repo.join("docs");
        fs::create_dir(&folder)?;
        // A missing Git directory makes the log fail inside any parent checkout.
        let git_file = folder.join(".git");
        fs::write(&git_file, "gitdir: missing-git-directory\n")?;
        let document = folder.join("production.md");
        fs::write(&document, "# Production\n")?;

        outside_reads::start();
        let paths =
            document_history_paths(&document, &folder, OsStr::new("production.md"), &mut source);
        let recorded = outside_reads::finish();
        assert!(paths.is_empty());
        let RecordedReads::Checkable(reads) = recorded else {
            return Err("the failed log must leave a checkable record".into());
        };
        assert!(matches!(outside_reads::check(&reads), ReadCheck::Unchanged));

        fs::remove_file(git_file)?;
        let _ = git_objects::read(&folder, &["init", "--quiet", "--template="])?;
        assert!(matches!(outside_reads::check(&reads), ReadCheck::Changed));
        Ok(())
    }
}
