//! Compare the bodies of a source declaration and a candidate.

use crate::declaration_source::BodyLines;
use crate::name_sites::NameSiteReading;

pub(super) fn preserved_lines(
    sites: &NameSiteReading,
    old: &BodyLines,
    new: &BodyLines,
    name: &str,
) -> usize {
    let NameSiteReading::Sites { sites } = sites else {
        return 0;
    };
    let mut replaced = String::new();
    let mut cursor = 0;
    for &[start, end] in sites {
        let Some(unchanged) = old.source.get(cursor..start) else {
            return 0;
        };
        replaced.extend(unchanged);
        replaced.push_str(name);
        cursor = end;
    }
    let Some(tail) = old.source.get(cursor..) else {
        return 0;
    };
    replaced.extend(tail);
    let lines = &new.lines;
    let mut counts = vec![0; lines.len() + 1];
    for line in replaced.split('\n') {
        let mut previous = 0;
        for (index, other) in lines.iter().enumerate() {
            let saved = counts[index + 1];
            counts[index + 1] = if line == *other {
                previous + 1
            } else {
                saved.max(counts[index])
            };
            previous = saved;
        }
    }
    counts[lines.len()]
}
