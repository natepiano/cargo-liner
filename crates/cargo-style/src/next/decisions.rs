//! Read decisions and their approval records.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::btree_map::Entry;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use super::constants::GENERATED_END;
use super::constants::GENERATED_START;
use super::constants::PARENT_LINE;
use super::decision_staff::DecisionStaff;
use super::decision_staff::MemberKind;
use super::decision_staff::Parent;
use super::state::NextState;
use super::state::ProposalsFolder;
use crate::declaration_reading::Answer;
use crate::outside_reads;
use crate::outside_reads::PathKind;
use crate::queue::proposal_header::ProposalHeader;
use crate::queue::request::QueueError;
use crate::rule_snapshot;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::sites::Catalog;

#[derive(Default)]
pub(super) struct DecisionFiles {
    files:               BTreeMap<PathBuf, DecisionDocument>,
    pub(super) approved: Vec<ApprovedDecision>,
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

impl<'a> DecisionStore<'a> {
    fn read(
        state: &'a NextState,
        catalog: &'a Catalog,
        families: &'a [Family],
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
                    .extend(document_folders(&doc.path));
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
            self.read_store(folder, StoreLocation::Current, &mut paths, &mut files);
        }
        if self.staff.has_unit(&self.owner) {
            for folder in self
                .folders
                .iter()
                .filter(|(owner, _)| *owner != &self.owner)
                .flat_map(|(_, folders)| folders)
                .filter(|folder| !current.contains(*folder))
            {
                self.read_store(folder, StoreLocation::Former, &mut paths, &mut files);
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
        location: StoreLocation,
        paths: &mut BTreeSet<PathBuf>,
        files: &mut DecisionFiles,
    ) {
        self.read_folder(folder, ArchiveSearch::Direct, location, paths, files);
        for archive in archives(folder) {
            self.read_folder(&archive, ArchiveSearch::Recursive, location, paths, files);
        }
    }

    fn read_folder(
        &self,
        folder: &Path,
        search: ArchiveSearch,
        location: StoreLocation,
        paths: &mut BTreeSet<PathBuf>,
        files: &mut DecisionFiles,
    ) {
        let Ok(entries) = outside_reads::read_dir(folder) else {
            return;
        };
        for entry in entries {
            let path = entry.path;
            if matches!(search, ArchiveSearch::Recursive) && entry.kind == PathKind::Folder {
                self.read_folder(&path, search, location, paths, files);
                continue;
            }
            if path.extension().is_none_or(|suffix| suffix != "md")
                || !outside_reads::is_file(&path)
                || !paths.insert(path.clone())
            {
                continue;
            }
            if let Some(doc) = files.document(&path)
                && let Some(decision) = self.approved_decision(doc, &path, location)
            {
                files.approved.push(decision);
            }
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
    pub(super) fn read(state: &NextState, catalog: &Catalog) -> Result<Self, QueueError> {
        match &state.proposals_folder {
            ProposalsFolder::Configured(folder) if !folder.as_os_str().is_empty() => {
                Ok(DecisionStore::read(state, catalog, &state.queue.families)?.decisions(folder))
            },
            _ => Ok(Self::default()),
        }
    }

    pub(super) fn document(&mut self, path: &Path) -> Option<&DecisionDocument> {
        if let Entry::Vacant(entry) = self.files.entry(path.to_owned()) {
            let text = outside_reads::read_to_string(path).ok()?;
            let _ = entry.insert(DecisionDocument { text });
        }
        self.files.get(path)
    }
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

fn document_folders(doc: &Path) -> BTreeSet<PathBuf> {
    let mut folders = BTreeSet::new();
    if let Ok(text) = outside_reads::read_to_string(doc)
        && let Some(folder) = text.lines().find_map(|line| document_folder(doc, line))
    {
        let _ = folders.insert(folder);
    }
    let (Some(parent), Some(name)) = (doc.parent(), doc.file_name()) else {
        return folders;
    };
    // The patches of the commits that touch the document follow from the commit list, which
    // costs a small part of the patch text to read again.
    if let Ok(output) = outside_reads::output_proved_by(
        Command::new("git")
            .arg("-C")
            .arg(parent)
            .args([
                "log",
                "--all",
                "--follow",
                "--format=",
                "--no-ext-diff",
                "--no-textconv",
                "-p",
                "--",
            ])
            .arg(name),
        Command::new("git")
            .arg("-C")
            .arg(parent)
            .args(["log", "--all", "--follow", "--format=%H", "--"])
            .arg(name),
    ) && output.status.success()
        && let Ok(text) = std::str::from_utf8(&output.stdout)
    {
        folders.extend(text.lines().filter_map(|line| {
            line.strip_prefix(['+', '-'])
                .and_then(|line| document_folder(doc, line))
        }));
    }
    folders
}

fn document_folder(doc: &Path, line: &str) -> Option<PathBuf> {
    let value = line.strip_prefix("- **Proposals:**")?.trim();
    let value = value
        .split_once('`')
        .and_then(|(_, tail)| tail.split_once('`'))
        .filter(|(quoted, _)| !quoted.is_empty())
        .map_or_else(
            || value.split(" — ").next().unwrap_or_default().trim(),
            |(quoted, _)| quoted,
        );
    if value.is_empty() {
        return None;
    }
    let path = if let Some(tail) = value.strip_prefix("~/") {
        outside_reads::home_dir()?.join(tail)
    } else {
        PathBuf::from(value)
    };
    let folder = if path.is_absolute() {
        path
    } else {
        doc.ancestors().nth(3)?.join(path)
    };
    Some(canonical_folder(folder))
}

const fn machine() -> &'static str {
    if cfg!(target_os = "macos") {
        "mac"
    } else {
        "natedev"
    }
}
