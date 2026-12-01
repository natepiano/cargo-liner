//! Batch files without splitting a directory that fits in one ticket.

use std::collections::BTreeMap;

use super::constants::READ_FILE_FLOOR;
use super::constants::READ_FILE_LIMIT;
use super::constants::READ_LINE_LIMIT;
use super::constants::STRUCTURE_FILE_FLOOR;
use super::constants::STRUCTURE_FILE_LIMIT;
use super::constants::STRUCTURE_LINE_LIMIT;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::tip_view;
use crate::tip_view::RepositoryTip;

#[derive(Clone, Copy)]
pub(crate) enum SliceKind {
    Read,
    Structure,
}

/// The file and line caps of one ticket, as Python `BatchLimits`.
pub(crate) struct Limits {
    pub(crate) files: usize,
    pub(crate) lines: usize,
    floor:            usize,
}

impl From<SliceKind> for Limits {
    fn from(kind: SliceKind) -> Self {
        match kind {
            SliceKind::Read => Self {
                files: READ_FILE_LIMIT,
                lines: READ_LINE_LIMIT,
                floor: READ_FILE_FLOOR,
            },
            SliceKind::Structure => Self {
                files: STRUCTURE_FILE_LIMIT,
                lines: STRUCTURE_LINE_LIMIT,
                floor: STRUCTURE_FILE_FLOOR,
            },
        }
    }
}

struct FileGroup<'a> {
    paths: Vec<&'a str>,
    lines: usize,
}

impl FileGroup<'_> {
    const fn exceeds(&self, limits: &Limits) -> bool {
        self.paths.len() > limits.files || self.lines > limits.lines
    }
}

pub(super) fn read_slices<'a>(
    source: &mut FindingSource<'_>,
    tip: &RepositoryTip,
    files: impl IntoIterator<Item = &'a str>,
    kind: SliceKind,
) -> Result<Vec<Vec<String>>, FindingSourceFailure> {
    let limits = Limits::from(kind);
    let mut directories = BTreeMap::<Vec<&str>, Vec<(&str, usize)>>::new();
    for path in files {
        if let Some(blob) = tip.blob(path) {
            let directory = path.rsplit_once('/').map_or(".", |(parent, _)| parent);
            directories
                .entry(tip_view::path_parts(directory).collect())
                .or_default()
                .push((path, source.line_count(blob)?));
        }
    }
    let mut groups = Vec::new();
    for mut directory in directories.into_values() {
        directory.sort_unstable();
        let group = FileGroup {
            paths: directory.iter().map(|(path, _)| *path).collect(),
            lines: directory.iter().map(|(_, count)| count).sum(),
        };
        if group.exceeds(&limits) {
            groups.extend(directory.into_iter().map(|(path, lines)| FileGroup {
                paths: vec![path],
                lines,
            }));
        } else {
            groups.push(group);
        }
    }
    Ok(balanced_slices(&groups, &limits))
}

type SliceCost = (usize, usize, usize);

fn balanced_slices(groups: &[FileGroup<'_>], limits: &Limits) -> Vec<Vec<String>> {
    let mut costs: Vec<SliceCost> = vec![(0, 0, 0); groups.len() + 1];
    let mut ends = vec![0; groups.len()];
    for start in (0..groups.len()).rev() {
        let mut files = 0;
        let mut lines = 0;
        let mut best = ((usize::MAX, usize::MAX, usize::MAX), start + 1);
        for (index, group) in groups.iter().enumerate().skip(start) {
            files += group.paths.len();
            lines += group.lines;
            if index > start && (files > limits.files || lines > limits.lines) {
                break;
            }
            let end = index + 1;
            let (under_floor, batches, size_cost) = costs[end];
            let cost = (
                under_floor + usize::from(files < limits.floor),
                batches + 1,
                size_cost + files * files,
            );
            best = best.min((cost, end));
        }
        (costs[start], ends[start]) = best;
    }
    let mut slices = Vec::new();
    let mut start = 0;
    while start < groups.len() {
        let end = ends[start];
        slices.push(
            groups[start..end]
                .iter()
                .flat_map(|group| group.paths.iter().map(|path| (*path).to_owned()))
                .collect(),
        );
        start = end;
    }
    slices
}
