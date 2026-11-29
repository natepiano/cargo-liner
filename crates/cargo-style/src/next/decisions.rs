//! Detect approved decisions for this production.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use super::decision_staff::DecisionStaff;
use super::decision_staff::MemberKind;
use crate::constants::UNCOVERED;
use crate::queue::proposal_header::ProposalHeader;
use crate::queue::request::QueueError;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::sites::Catalog;

struct DecisionStore<'a> {
    owner:    &'a str,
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
        owner: &'a str,
        catalog: &'a Catalog,
        families: &'a [Family],
    ) -> Result<Self, QueueError> {
        let staff = DecisionStaff::read()?;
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

    fn has_approval(&self, configured: &Path) -> bool {
        let mut current = BTreeSet::from([canonical_folder(configured.to_owned())]);
        current.extend(self.folders.get(self.owner).into_iter().flatten().cloned());
        if current
            .iter()
            .any(|folder| self.has_in_store(folder, StoreLocation::Current, &current))
        {
            return true;
        }
        self.staff.has_unit(self.owner)
            && self
                .folders
                .iter()
                .filter(|(owner, _)| *owner != self.owner)
                .flat_map(|(_, folders)| folders)
                .filter(|folder| !current.contains(*folder))
                .any(|folder| self.has_in_store(folder, StoreLocation::Former, &current))
    }

    fn has_in_store(
        &self,
        folder: &Path,
        location: StoreLocation,
        current: &BTreeSet<PathBuf>,
    ) -> bool {
        self.has_decision(folder, ArchiveSearch::Direct, location, current)
            || archives(folder).any(|archive| {
                self.has_decision(&archive, ArchiveSearch::Recursive, location, current)
            })
    }

    fn has_decision(
        &self,
        folder: &Path,
        search: ArchiveSearch,
        location: StoreLocation,
        current: &BTreeSet<PathBuf>,
    ) -> bool {
        let Ok(entries) = fs::read_dir(folder) else {
            return false;
        };
        entries.filter_map(Result::ok).any(|entry| {
            let path = entry.path();
            if matches!(search, ArchiveSearch::Recursive)
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                return self.has_decision(&path, search, location, current);
            }
            if path.extension().is_none_or(|suffix| suffix != "md") || !path.is_file() {
                return false;
            }
            if location == StoreLocation::Former && current.iter().any(|root| holds(root, &path)) {
                return false;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                return false;
            };
            self.owns_decision(&ProposalHeader::from(text.as_str()), &path, location)
        })
    }

    fn owns_decision(
        &self,
        header: &ProposalHeader<'_>,
        path: &Path,
        location: StoreLocation,
    ) -> bool {
        let rule = header.value("style_rule");
        header.value("status") == "open"
            && ["proposal", "style"].iter().all(|tag| header.values("tags").contains(tag))
            && !header.value("unit").is_empty()
            && header.value("style_answer") != "declined"
            && !header.value("style_crate").is_empty()
            && !header.value("style_rule_blob").is_empty()
            && self.catalog.rule(rule.strip_suffix(UNCOVERED).unwrap_or(rule)).is_ok_and(|rule| {
                matches!(rule.policy.family, RuleFamily::Known(family) if self.families.contains(&family))
            })
            && self.owns_proposal(header, path, location)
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
                row.parent.is(self.owner)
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
        owners.next().is_some_and(|(owner, _)| owner == self.owner) && owners.next().is_none()
    }
}

pub(super) fn approved(
    folder: &Path,
    owner: &str,
    catalog: &Catalog,
    families: &[Family],
) -> Result<bool, QueueError> {
    if folder.as_os_str().is_empty() {
        return Ok(false);
    }
    Ok(DecisionStore::read(owner, catalog, families)?.has_approval(folder))
}

fn registered_folders() -> BTreeMap<String, BTreeSet<PathBuf>> {
    let root = env::var_os("SHOWRUNNER_STATE_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|home| home.join(".local/state/showrunner")));
    let Some(root) = root else {
        return BTreeMap::new();
    };
    let Ok(entries) = fs::read_dir(root.join("review-folders")) else {
        return BTreeMap::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let owner = entry.file_name().into_string().ok()?;
            let bytes = fs::read(entry.path().join("proposal.json")).ok()?;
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

fn canonical_folder(folder: PathBuf) -> PathBuf { fs::canonicalize(&folder).unwrap_or(folder) }

fn document_folders(doc: &Path) -> BTreeSet<PathBuf> {
    let mut folders = BTreeSet::new();
    if let Ok(text) = fs::read_to_string(doc)
        && let Some(folder) = text.lines().find_map(|line| document_folder(doc, line))
    {
        let _ = folders.insert(folder);
    }
    let (Some(parent), Some(name)) = (doc.parent(), doc.file_name()) else {
        return folders;
    };
    if let Ok(output) = Command::new("git")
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
        .arg(name)
        .output()
        && output.status.success()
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
        env::home_dir()?.join(tail)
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
