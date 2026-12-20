//! Map the source coordinate of an outside rename.

use std::collections::HashMap;
use std::ops::Range;

use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use serde::de::Error as _;

use crate::constants::AUTOJUNK_MIN_LINES;
use crate::constants::AUTOJUNK_POPULARITY_DIVISOR;
use crate::declaration_source::DeclarationFile;
use crate::declarations::DeclarationAt;
use crate::same_declaration::Declaration;
use crate::same_declaration::Owner;
use crate::source_lines;
use crate::source_sites;

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum MappedSite {
    MappedDeclaration {
        #[serde(flatten)]
        site: MappedDeclaration,
    },
    MappedNoDeclaration {
        path: String,
        line: usize,
    },
    UnmappedSite {
        reason: MappingFailure,
    },
}

impl MappedSite {
    pub(crate) fn description(&self) -> String {
        match self {
            Self::MappedDeclaration { site } => {
                let declaration = &site.declaration;
                let name = match declaration.owner() {
                    Owner::ModuleItem => declaration.name().to_owned(),
                    Owner::ImplOrTraitItem { name } => format!("{name}::{}", declaration.name()),
                };
                format!(
                    "mapped site {}:{} declares {} {name}",
                    site.path,
                    site.line,
                    declaration.keyword()
                )
            },
            Self::MappedNoDeclaration { path, line } => {
                format!("mapped site {path}:{line} declares no declaration")
            },
            Self::UnmappedSite { reason } => format!("mapped site unresolved: {}", reason.label()),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct MappedDeclaration {
    path:                   String,
    pub(crate) line:        usize,
    pub(crate) declaration: Declaration,
}

#[derive(Clone, Copy)]
pub(crate) enum MappingFailure {
    Deleted,
    Unreadable,
    Ambiguous,
    Outside,
}

impl MappingFailure {
    const ALL: [Self; 4] = [
        Self::Deleted,
        Self::Unreadable,
        Self::Ambiguous,
        Self::Outside,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Deleted => "source site deleted",
            Self::Unreadable => "source mapping unreadable",
            Self::Ambiguous => "several declarations own mapped site",
            Self::Outside => "mapped site outside destination",
        }
    }
}

impl Serialize for MappingFailure {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.label())
    }
}

impl<'de> Deserialize<'de> for MappingFailure {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let label = String::deserialize(deserializer)?;
        Self::ALL
            .into_iter()
            .find(|failure| failure.label() == label)
            .ok_or_else(|| D::Error::custom(format!("unknown outside mapping failure {label:?}")))
    }
}

pub(crate) enum OutsidePatch {
    Hunks(Vec<LineHunk>),
    Unreadable,
}

pub(crate) struct LineHunk {
    old: Range<usize>,
    new: Range<usize>,
}

impl OutsidePatch {
    pub(crate) fn from_myers(diff: &str) -> Self {
        let hunks: Vec<_> = diff.split('\n').filter_map(LineHunk::from_header).collect();
        if hunks.is_empty() && !source_sites::trim(diff).is_empty() {
            Self::Unreadable
        } else {
            Self::Hunks(hunks)
        }
    }

    pub(crate) fn from_normalized_lines(before: &DeclarationFile, after: &DeclarationFile) -> Self {
        let normalize = |file: &DeclarationFile| {
            let mut text = file.normalized_text().to_owned();
            text.push('\n');
            text
        };
        let before = normalize(before);
        let after = normalize(after);
        let before: Vec<_> = source_lines::split_lines(&before).collect();
        let after: Vec<_> = source_lines::split_lines(&after).collect();
        Self::Hunks(matching_hunks(&before, &after))
    }

    pub(crate) fn map(&self, path: &str, line: usize, destination: &DeclarationFile) -> MappedSite {
        let target = match self.coordinate(line, destination.line_count()) {
            Ok(target) => target,
            Err(reason) => return MappedSite::UnmappedSite { reason },
        };
        let DeclarationAt::Named(item) = destination.at(target) else {
            return MappedSite::MappedNoDeclaration {
                path: path.to_owned(),
                line: target,
            };
        };
        if destination.items().iter().any(|other| {
            other != item
                && (target == *other.lines().start()
                    || target == other.keyword_line()
                    || target == *other.lines().end())
        }) {
            return MappedSite::UnmappedSite {
                reason: MappingFailure::Ambiguous,
            };
        }
        MappedSite::MappedDeclaration {
            site: MappedDeclaration {
                path:        path.to_owned(),
                line:        target,
                declaration: item.into(),
            },
        }
    }

    fn coordinate(&self, line: usize, line_count: usize) -> Result<usize, MappingFailure> {
        if line == 0 {
            return Err(MappingFailure::Outside);
        }
        let Self::Hunks(hunks) = self else {
            return Err(MappingFailure::Unreadable);
        };
        let mut offset = 0_i128;
        for hunk in hunks {
            if hunk.old.contains(&line) {
                if hunk.new.is_empty() {
                    return Err(MappingFailure::Deleted);
                }
                let mapped = hunk.new.start + (line - hunk.old.start).min(hunk.new.len() - 1);
                return in_source(mapped, line_count);
            }
            let past = if hunk.old.is_empty() {
                hunk.old.start < line
            } else {
                hunk.old.end <= line
            };
            if !past {
                break;
            }
            offset += hunk.new.len() as i128 - hunk.old.len() as i128;
        }
        let mapped = usize::try_from(line as i128 + offset).map_err(|_| MappingFailure::Outside)?;
        in_source(mapped, line_count)
    }
}

fn in_source(line: usize, line_count: usize) -> Result<usize, MappingFailure> {
    if (1..=line_count).contains(&line) {
        Ok(line)
    } else {
        Err(MappingFailure::Outside)
    }
}

impl LineHunk {
    fn from_header(line: &str) -> Option<Self> {
        let header = source_lines::patch_header(line)?;
        Some(Self {
            old: header.old.start..header.old.start.saturating_add(header.old.count),
            new: header.new.start..header.new.start.saturating_add(header.new.count),
        })
    }

    fn from_gap(old: Range<usize>, new: Range<usize>) -> Self {
        let old_start = old.start + usize::from(!old.is_empty());
        let new_start = new.start + usize::from(!new.is_empty());
        Self {
            old: old_start..old_start + old.len(),
            new: new_start..new_start + new.len(),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct EqualRun {
    old:    usize,
    new:    usize,
    length: usize,
}

/// Match the equal runs from Python's `SequenceMatcher` with the default `autojunk` setting.
fn matching_hunks(before: &[&str], after: &[&str]) -> Vec<LineHunk> {
    let mut positions: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, &line) in after.iter().enumerate() {
        positions.entry(line).or_default().push(index);
    }
    if after.len() >= AUTOJUNK_MIN_LINES {
        let limit = after.len() / AUTOJUNK_POPULARITY_DIVISOR + 1;
        positions.retain(|_, indices| indices.len() <= limit);
    }
    let mut pending = vec![(0..before.len(), 0..after.len())];
    let mut equal = Vec::new();
    while let Some((old, new)) = pending.pop() {
        let run = longest_run(before, after, &positions, old.clone(), new.clone());
        if run.length == 0 {
            continue;
        }
        equal.push(run);
        if old.start < run.old && new.start < run.new {
            pending.push((old.start..run.old, new.start..run.new));
        }
        if run.old + run.length < old.end && run.new + run.length < new.end {
            pending.push((run.old + run.length..old.end, run.new + run.length..new.end));
        }
    }
    equal.sort_unstable_by_key(|run| (run.old, run.new));
    equal.push(EqualRun {
        old:    before.len(),
        new:    after.len(),
        length: 0,
    });
    let mut hunks = Vec::new();
    let mut old_end = 0;
    let mut new_end = 0;
    for run in equal {
        if old_end < run.old || new_end < run.new {
            hunks.push(LineHunk::from_gap(old_end..run.old, new_end..run.new));
        }
        old_end = run.old + run.length;
        new_end = run.new + run.length;
    }
    hunks
}

fn longest_run(
    before: &[&str],
    after: &[&str],
    positions: &HashMap<&str, Vec<usize>>,
    old: Range<usize>,
    new: Range<usize>,
) -> EqualRun {
    let mut best = EqualRun {
        old:    old.start,
        new:    new.start,
        length: 0,
    };
    let mut previous = HashMap::new();
    let mut current = HashMap::new();
    for i in old.clone() {
        if let Some(indices) = positions.get(before[i]) {
            let first = indices.partition_point(|&j| j < new.start);
            for &j in &indices[first..] {
                if j >= new.end {
                    break;
                }
                let length = previous.get(&j).copied().unwrap_or(0) + 1;
                current.insert(j + 1, length);
                if length > best.length {
                    best = EqualRun {
                        old: i + 1 - length,
                        new: j + 1 - length,
                        length,
                    };
                }
            }
        }
        std::mem::swap(&mut previous, &mut current);
        current.clear();
    }
    // Popular lines cannot seed a match. They can extend an equal run.
    while best.old > old.start
        && best.new > new.start
        && before[best.old - 1] == after[best.new - 1]
    {
        best.old -= 1;
        best.new -= 1;
        best.length += 1;
    }
    while best.old + best.length < old.end
        && best.new + best.length < new.end
        && before[best.old + best.length] == after[best.new + best.length]
    {
        best.length += 1;
    }
    best
}

#[cfg(test)]
mod tests {
    use super::MappedSite;
    use super::MappingFailure;
    use super::OutsidePatch;
    use crate::declaration_source::DeclarationFile;
    use crate::declaration_source::ReadableBody;
    use crate::declarations::DeclarationAt;

    const ORIGINAL: &str = "#[test]\nfn original() {\n    let rows = collect();\n    serve(move |answers| { publish(answers); });\n    rows();\n}\n";

    #[test]
    fn myers_reports_a_deleted_site_when_the_file_becomes_empty() {
        let patch = OutsidePatch::from_myers(
            "diff --git a/a.rs b/a.rs
index 82dce8242..e69de29bb 100644
--- a/a.rs
+++ b/a.rs
@@ -1,6 +0,0 @@
-#[test]
-fn original() {
-    let rows = collect();
-    serve(move |answers| { publish(answers); });
-    rows();
-}
",
        );
        assert!(matches!(
            patch.map("a.rs", 3, &DeclarationFile::from("")),
            MappedSite::UnmappedSite {
                reason: MappingFailure::Deleted,
            }
        ));
    }

    #[test]
    fn mapped_methods_display_the_implementing_type() {
        for header in [
            "impl Trait for Type",
            "impl<T> crate::traits::Trait<T> for Type<T>",
            "impl<T> Trait for Type<T> where T: for<'a> Fn(&'a str)",
            "impl<T: for<'a> Fn(&'a str)> Trait for Type<T>",
        ] {
            let source = format!("{header} {{\n    fn method(&self) {{}}\n}}\n");
            let file = DeclarationFile::from(source.as_str());
            let patch = OutsidePatch::from_normalized_lines(&file, &file);
            assert_eq!(
                patch.map("a.rs", 2, &file).description(),
                "mapped site a.rs:2 declares fn Type::method"
            );
        }
    }

    #[test]
    fn outside_rename_maps_headers_and_body_coordinates() {
        let source = ORIGINAL;
        let target = format!("// inserted\n{}", source.replace("original", "renamed"));
        let file = DeclarationFile::from(source);
        for (after, line, expected) in [
            (target.as_str(), 3, "mapped site a.rs:4 declares fn renamed"),
            (target.as_str(), 2, "mapped site a.rs:3 declares fn renamed"),
            (
                "fn a() {} fn b() {}\n",
                2,
                "mapped site unresolved: several declarations own mapped site",
            ),
            (
                "use crate::x;\n",
                2,
                "mapped site a.rs:1 declares no declaration",
            ),
        ] {
            let destination = DeclarationFile::from(after);
            let patch = OutsidePatch::from_normalized_lines(&file, &destination);
            assert_eq!(
                patch.map("a.rs", line, &destination).description(),
                expected
            );
        }
    }

    #[test]
    fn declaration_bodies_and_parents_exclude_unrelated_lines() -> Result<(), &'static str> {
        let source = ORIGINAL;
        let file = DeclarationFile::from(source);
        let DeclarationAt::Named(item) = file.at(3) else {
            return Err("missing owner");
        };
        assert_eq!(item.name, "original");
        assert_eq!(item.keyword(), "fn");
        assert!(item.is_module_item());
        let ReadableBody::Lines(body) = file.readable_body(item) else {
            return Err("missing body");
        };
        assert_eq!(
            body.lines,
            [
                "    let rows = collect();",
                "    serve(move |answers| { publish(answers); });",
                "    rows();"
            ]
        );
        let file = DeclarationFile::from(
            "struct Type {\n    value: u32,\n}\ntrait Trait {\n    fn child() { first(); }\n}\n",
        );
        let DeclarationAt::Named(child) = file.at(5) else {
            return Err("missing child");
        };
        let DeclarationAt::Named(parent) = file.lexical_parent(child) else {
            return Err("missing parent");
        };
        assert_eq!(parent.name, "Trait");
        assert_eq!(parent.keyword(), "trait");
        assert!(parent.is_module_item());
        let aliases = DeclarationFile::from("type Alias = u32;\nfn nearby() { first(); }\n");
        assert!(matches!(
            aliases.readable_body(&aliases.items()[0]),
            ReadableBody::Unreadable
        ));
        Ok(())
    }
}
