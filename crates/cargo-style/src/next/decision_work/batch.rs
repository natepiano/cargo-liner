//! Fill one proposal ticket from buildable decisions.

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;

use super::evidence;
use super::selection::DecisionCandidate;
use super::selection::DecisionSelection;
use super::selection::PlannedChange;
use crate::ledger_read::decisions::FindingKind;
use crate::queue::reply::ProposalDecisions;
use crate::queue::request::QueueError;
use crate::queue::slices::Limits;
use crate::queue::slices::SliceKind;
use crate::rule_snapshot::Family;
use crate::sites::ProposalMode;
use crate::sites::Tier;

/// One crate's approved findings, selected under the file and line caps.
pub(in crate::next) struct DecisionBatch {
    pub(in crate::next) member:    String,
    pub(in crate::next) files:     Vec<String>,
    pub(in crate::next) rules:     Vec<String>,
    /// The decisions in selection order; the first is the primary decision.
    pub(in crate::next) decisions: Vec<PathBuf>,
    finding_ids:                   Vec<String>,
}

/// One finding that the batch admitted, with the decision that holds it.
struct Admitted {
    issue:       PathBuf,
    id:          String,
    path:        String,
    restructure: StructureLimit,
}

/// Whether an admitted finding puts the batch under the structure caps.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StructureLimit {
    Applies,
    DoesNotApply,
}

impl DecisionBatch {
    /// The decision columns of the proposal ticket that builds this batch.
    pub(in crate::next) fn proposal_decisions(&self) -> ProposalDecisions {
        ProposalDecisions {
            proposal:    self.decisions[0].clone(),
            proposals:   self
                .decisions
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            finding_ids: self
                .finding_ids
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        }
    }
}

fn module_paths(file: &str) -> [&Path; 2] {
    [
        Path::new(file),
        Path::new(file.strip_suffix(".rs").unwrap_or(file)),
    ]
}

fn reserve_moves<'a>(
    ordered: &[(&'a str, &'a PlannedChange)],
    deferred: &mut HashSet<&'a str>,
) -> HashSet<&'a Path> {
    let mut destinations = HashSet::new();
    let mut reserved = HashSet::new();
    let mut occupied = HashSet::new();
    for &(id, change) in ordered {
        let PlannedChange::File { plan, .. } = change else {
            continue;
        };
        let paths = || {
            plan.moves()
                .flat_map(|item| [&item.old, &item.new])
                .flat_map(|file| module_paths(file))
        };
        if paths()
            .any(|path| occupied.contains(path) || path.ancestors().any(|p| reserved.contains(p)))
        {
            deferred.insert(id);
            continue;
        }
        for item in plan.moves() {
            destinations.extend(module_paths(&item.new));
            destinations.insert(module_paths(&item.old)[1]);
        }
        reserved.extend(paths());
        occupied.extend(paths().flat_map(Path::ancestors));
    }
    destinations
}

/// Reserve both module folders and the destination before accepting source edits.
/// New source edits can delay a filed rename. An edit that cannot follow stays open for a new
/// reading.
fn deferred_changes<'a>(ordered: &[(&'a str, &'a PlannedChange)]) -> HashSet<&'a str> {
    let mut deferred = HashSet::new();
    let destinations = reserve_moves(ordered, &mut deferred);
    let blocked = |files: &[String]| {
        files
            .iter()
            .flat_map(|file| Path::new(file).ancestors())
            .any(|path| destinations.contains(path))
    };
    let mut edited = HashSet::<&String>::new();
    for &(id, change) in ordered {
        if let PlannedChange::Edit(files) = change {
            if blocked(files) {
                deferred.insert(id);
            } else {
                edited.extend(files);
            }
        }
    }
    let mut parts = HashSet::new();
    let mut leaves = HashSet::new();
    let mut renamed = HashSet::<&String>::new();
    for &(id, change) in ordered {
        let PlannedChange::Qualified {
            owner,
            old,
            new,
            files,
        } = change
        else {
            continue;
        };
        let names = [old.as_str(), new.as_str()];
        if blocked(files)
            || files.iter().any(|file| edited.contains(file))
            || names.iter().any(|name| parts.contains(name))
            || owner.split("::").any(|part| leaves.contains(part))
        {
            deferred.insert(id);
            continue;
        }
        leaves.extend(names);
        parts.extend(owner.split("::").chain(names));
        renamed.extend(files);
    }
    let mut bindings = Vec::new();
    let mut sources = HashMap::new();
    let mut targets = HashMap::new();
    for &(id, change) in ordered {
        if let PlannedChange::Binding {
            path,
            old,
            new,
            files,
        } = change
        {
            let first_new = *sources.entry((path, old)).or_insert(new);
            let first_old = *targets.entry((path, new)).or_insert(old);
            if first_new != new
                || first_old != old
                || blocked(files)
                || files
                    .iter()
                    .any(|file| edited.contains(file) || renamed.contains(file))
            {
                deferred.insert(id);
            } else {
                bindings.extend(files.iter());
            }
        }
    }
    renamed.extend(bindings);
    for &(id, change) in ordered {
        if let PlannedChange::File { plan, files } = change
            && (plan.moves().any(|item| edited.contains(&item.old))
                || files.iter().any(|file| renamed.contains(file)))
        {
            deferred.insert(id);
        }
    }
    deferred
}

impl DecisionSelection<'_, '_> {
    fn conflicts<'a>(&self, candidates: &[&'a DecisionCandidate]) -> HashSet<&'a str> {
        let changes: HashMap<_, _> = candidates
            .iter()
            .filter(|candidate| candidate.member == candidates[0].member)
            .flat_map(|candidate| &candidate.findings)
            .map(|(id, change)| (id.as_str(), change))
            .collect();
        let ordered = self
            .decisions
            .rows
            .findings
            .iter()
            .filter_map(|row| {
                changes
                    .get_key_value(row.id.as_str())
                    .map(|(&id, &change)| (id, change))
            })
            .collect::<Vec<_>>();
        deferred_changes(&ordered)
    }

    /// Fill one rule and crate, then add same-family findings on its selected files.
    ///
    /// `candidates` are in work order and share `family`; the first is the primary decision.
    pub(in crate::next) fn fill_batch(
        &mut self,
        candidates: &[&DecisionCandidate],
        family: Family,
    ) -> Result<DecisionBatch, QueueError> {
        let deferred = self.conflicts(candidates);
        let first = candidates
            .iter()
            .copied()
            .find(|candidate| {
                candidate.member == candidates[0].member
                    && candidate
                        .findings
                        .iter()
                        .any(|(id, _)| !deferred.contains(id.as_str()))
            })
            .unwrap_or(candidates[0]);
        let primary: Vec<_> = candidates
            .iter()
            .copied()
            .filter(|candidate| candidate.member == first.member && candidate.rule == first.rule)
            .collect();
        let primary_files: BTreeSet<String> = primary
            .iter()
            .flat_map(|candidate| &candidate.findings)
            .filter(|(id, _)| !deferred.contains(id.as_str()))
            .map(|(id, _)| self.decisions.finding(id).map(|row| row.path.clone()))
            .collect::<Result<_, QueueError>>()?;
        let lengths = self.line_counts(&primary_files)?;
        let mut selected = Vec::new();
        for path in &primary_files {
            for candidate in &primary {
                for (id, _) in &candidate.findings {
                    if !deferred.contains(id.as_str()) && &self.decisions.finding(id)?.path == path
                    {
                        let finding = self.admission(candidate, id)?;
                        admit(&mut selected, finding, &lengths);
                    }
                }
            }
        }
        let files: BTreeSet<String> = selected
            .iter()
            .map(|finding| finding.path.clone())
            .collect();
        for candidate in candidates {
            if candidate.member == first.member
                && candidate.family == family
                && candidate.rule != first.rule
            {
                for (id, _) in &candidate.findings {
                    if !deferred.contains(id.as_str())
                        && files.contains(&self.decisions.finding(id)?.path)
                    {
                        let finding = self.admission(candidate, id)?;
                        admit(&mut selected, finding, &lengths);
                    }
                }
            }
        }
        let mut finding_ids = Vec::new();
        let mut decisions = Vec::new();
        for finding in selected {
            if !finding_ids.contains(&finding.id) {
                finding_ids.push(finding.id);
            }
            if !decisions.contains(&finding.issue) {
                decisions.push(finding.issue);
            }
        }
        let rules = finding_ids
            .iter()
            .map(|id| self.decisions.finding(id).map(|row| row.rule.clone()))
            .collect::<Result<BTreeSet<_>, QueueError>>()?;
        let files = finding_ids
            .iter()
            .map(|id| self.decisions.finding(id).map(|row| row.path.clone()))
            .collect::<Result<BTreeSet<_>, QueueError>>()?;
        Ok(DecisionBatch {
            member: first.member.clone(),
            files: files.into_iter().collect(),
            rules: rules.into_iter().collect(),
            decisions,
            finding_ids,
        })
    }

    fn admission(&self, candidate: &DecisionCandidate, id: &str) -> Result<Admitted, QueueError> {
        let rule = self.catalog.rule(&candidate.rule)?;
        let finding = self.decisions.finding(id)?;
        let kind = if rule.policy.tier == Tier::D || rule.mode == ProposalMode::Restructure {
            FindingKind::Restructure
        } else {
            finding.kind
        };
        let restructure = if kind == FindingKind::Restructure
            && !self
                .state
                .mechanical_rules
                .contains(evidence::rule_stem(&candidate.rule))
        {
            StructureLimit::Applies
        } else {
            StructureLimit::DoesNotApply
        };
        Ok(Admitted {
            issue: candidate.issue.clone(),
            id: id.to_owned(),
            path: finding.path.clone(),
            restructure,
        })
    }

    /// Source lengths at the synced tip.
    fn line_counts(
        &mut self,
        paths: &BTreeSet<String>,
    ) -> Result<HashMap<String, usize>, QueueError> {
        let tip = self.source.tip(self.synced)?;
        let mut lengths = HashMap::new();
        for path in paths {
            let blob = tip.blob(path).ok_or_else(|| {
                QueueError::Assignment(format!("{path} is not in synced commit {}", self.synced))
            })?;
            let _ = lengths.insert(path.clone(), self.source.line_count(blob)?);
        }
        Ok(lengths)
    }
}

/// Admit a finding when it keeps the batch to one file or under the caps.
fn admit(selected: &mut Vec<Admitted>, finding: Admitted, lengths: &HashMap<String, usize>) {
    let paths: BTreeSet<&str> = selected
        .iter()
        .map(|admitted| admitted.path.as_str())
        .chain(std::iter::once(finding.path.as_str()))
        .collect();
    let kind = if selected
        .iter()
        .chain(std::iter::once(&finding))
        .any(|admitted| admitted.restructure == StructureLimit::Applies)
    {
        SliceKind::Structure
    } else {
        SliceKind::Read
    };
    let limits = Limits::from(kind);
    // The oversized-first-file exception never permits a second file.
    if paths.len() == 1
        || paths.len() <= limits.files
            && paths.iter().map(|path| lengths[*path]).sum::<usize>() <= limits.lines
    {
        selected.push(finding);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use super::Admitted;
    use super::PlannedChange;
    use super::StructureLimit;
    use super::admit;
    use super::deferred_changes;
    use crate::queue::slices::Limits;
    use crate::queue::slices::SliceKind;
    use crate::rename_classifiers::FileRename;
    use crate::rename_classifiers::FileRenamePlan;

    const FIRST: &str = "src/a.rs";
    const SECOND: &str = "src/b.rs";

    fn file_move(old: &str, new: &str) -> PlannedChange {
        PlannedChange::File {
            files: vec![old.to_owned(), new.to_owned()],
            plan:  FileRenamePlan {
                first:      FileRename {
                    old: old.to_owned(),
                    new: new.to_owned(),
                },
                companions: Vec::new(),
            },
        }
    }

    fn qualified(owner: &str, old: &str, new: &str) -> PlannedChange {
        PlannedChange::Qualified {
            owner: owner.to_owned(),
            old:   old.to_owned(),
            new:   new.to_owned(),
            files: vec![FIRST.to_owned()],
        }
    }

    #[test]
    fn conflicts_follow_source_destination_and_creation_order() {
        let change = file_move(FIRST, "src/meter.rs");
        for (file, other, loser) in [
            (FIRST, SECOND, "move"),
            ("src/a/helper.rs", SECOND, "edit"),
            ("src/meter.rs", SECOND, "edit"),
            ("src/meter/helper.rs", SECOND, "edit"),
            ("src/meter/helper.rs", FIRST, "edit"),
        ] {
            let edit = PlannedChange::Edit(vec![other.to_owned(), file.to_owned()]);
            let mut pair = [("move", &change), ("edit", &edit)];
            for _ in 0..2 {
                assert_eq!(deferred_changes(&pair), [loser].into(), "{file}");
                pair.reverse();
            }
        }
        let local = |old: &str, new: &str| PlannedChange::Binding {
            path:  FIRST.into(),
            old:   old.into(),
            new:   new.into(),
            files: vec![FIRST.into()],
        };
        let binding = local("height", "size");
        let requests = [
            ("a", &binding),
            ("b", &local("width", "size")),
            ("c", &local("width", "pixels")),
        ];
        assert_eq!(deferred_changes(&requests), ["b", "c"].into());
        let original = qualified("Kind", "Old", "Current");
        for (first, second) in [
            (&binding, local("width", "size")),
            (&binding, local("height", "rows")),
            (&change, file_move(SECOND, "src/meter.rs")),
            (&original, qualified("::Kind", "Current", "Latest")),
            (&original, qualified("Kind", "Other", "Current")),
            (&original, qualified("nested::Kind", "Current", "Latest")),
            (&original, qualified("nested", "Kind", "Category")),
            (&original, qualified("Kind", "Old", "New")),
        ] {
            let mut pair = [("a", first), ("b", &second)];
            for _ in 0..2 {
                assert_eq!(deferred_changes(&pair), [pair[1].0].into());
                pair.reverse();
            }
        }
        let edit = PlannedChange::Edit(vec![FIRST.to_owned()]);
        let mut shared_move = file_move(FIRST, "src/meter.rs");
        let mut shared_type = qualified("a", "Old", "Fresh");
        if let PlannedChange::File { files, .. } = &mut shared_move {
            files.push("src/lib.rs".to_owned());
        }
        if let PlannedChange::Qualified { files, .. } = &mut shared_type {
            files.push("src/lib.rs".to_owned());
        }
        let second = qualified("Kind", "C", "D");
        for (first, later) in [
            (&edit, &binding),
            (&edit, &original),
            (&original, &binding),
            (&binding, &change),
            (&original, &change),
            (&shared_type, &shared_move),
        ] {
            let mut pair = [("first", first), ("later", later)];
            for _ in 0..2 {
                assert_eq!(deferred_changes(&pair), ["later"].into());
                pair.reverse();
            }
        }
        let other_binding = local("width", "columns");
        let equal = local("height", "size");
        for (left, right) in [
            (&binding, &other_binding),
            (&binding, &equal),
            (&original, &second),
        ] {
            let mut pair = [("left", left), ("right", right)];
            for _ in 0..2 {
                assert!(deferred_changes(&pair).is_empty());
                pair.reverse();
            }
        }
        let independent: Vec<_> = (0..500)
            .map(|n| {
                let id = n.to_string();
                (
                    id,
                    file_move(&format!("src/old{n}.rs"), &format!("src/new{n}.rs")),
                )
            })
            .collect();
        let rows = independent
            .iter()
            .map(|(id, change)| (id.as_str(), change))
            .collect::<Vec<_>>();
        assert!(deferred_changes(&rows).is_empty());
    }

    #[test]
    fn secondary_structure_findings_preserve_a_primary_batch_above_the_structure_line_cap() {
        let structure = Limits::from(SliceKind::Structure);
        let lines = structure.lines / 2 + 1;
        let lengths = HashMap::from([(FIRST.to_owned(), lines), (SECOND.to_owned(), lines)]);
        let mut selected = Vec::new();
        admit(&mut selected, rename(FIRST), &lengths);
        admit(&mut selected, rename(SECOND), &lengths);
        admit(&mut selected, structure_finding(FIRST), &lengths);
        admit(&mut selected, structure_finding(SECOND), &lengths);
        assert_eq!(ids(&selected), [FIRST, SECOND]);

        let mut later = Vec::new();
        admit(&mut later, structure_finding(FIRST), &lengths);
        admit(&mut later, structure_finding(SECOND), &lengths);
        assert_eq!(ids(&later), [format!("structure:{FIRST}")]);
    }

    #[test]
    fn secondary_structure_findings_count_each_shared_file_and_its_lines_once() {
        let structure = Limits::from(SliceKind::Structure);
        let lengths = HashMap::from([
            (FIRST.to_owned(), structure.lines / 2),
            (SECOND.to_owned(), structure.lines - structure.lines / 2),
        ]);
        let mut selected = Vec::new();
        admit(&mut selected, rename(FIRST), &lengths);
        admit(&mut selected, rename(SECOND), &lengths);
        admit(&mut selected, structure_finding(FIRST), &lengths);
        admit(&mut selected, structure_finding(SECOND), &lengths);

        assert_eq!(
            ids(&selected),
            [
                FIRST.to_owned(),
                SECOND.to_owned(),
                format!("structure:{FIRST}"),
                format!("structure:{SECOND}"),
            ],
        );
    }

    #[test]
    fn unselected_structure_findings_keep_the_rename_file_limit() {
        let structure = Limits::from(SliceKind::Structure);
        let files: Vec<_> = (0..=structure.files)
            .map(|index| format!("src/part_{index:02}.rs"))
            .collect();
        let last = "src/z.rs";
        let mut lengths: HashMap<_, _> = files.iter().cloned().map(|path| (path, 1)).collect();
        let _ = lengths.insert(last.to_owned(), structure.lines + 1);
        let mut selected = Vec::new();
        for path in &files {
            admit(&mut selected, rename(path), &lengths);
        }
        admit(&mut selected, structure_finding(last), &lengths);
        for path in &files {
            admit(&mut selected, structure_finding(path), &lengths);
        }

        assert_eq!(ids(&selected), files);
    }

    fn ids(selected: &[Admitted]) -> Vec<&str> {
        selected.iter().map(|finding| finding.id.as_str()).collect()
    }

    fn rename(path: &str) -> Admitted {
        Admitted {
            issue:       PathBuf::from("first.md"),
            id:          path.to_owned(),
            path:        path.to_owned(),
            restructure: StructureLimit::DoesNotApply,
        }
    }

    fn structure_finding(path: &str) -> Admitted {
        Admitted {
            issue:       PathBuf::from("second.md"),
            id:          format!("structure:{path}"),
            path:        path.to_owned(),
            restructure: StructureLimit::Applies,
        }
    }
}
