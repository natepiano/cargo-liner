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

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::preserved_lines;
    use crate::declaration_source::DeclarationFile;
    use crate::declaration_source::ReadableBody;
    use crate::declarations::DeclarationAt;

    fn preserved(before: &str, after: &str) -> Result<usize, Box<dyn Error>> {
        let old = DeclarationFile::from(before);
        let new = DeclarationFile::from(after);
        let original = &old.items()[0];
        let renamed = &new.items()[0];
        let ReadableBody::Lines(left) = old.readable_body(original) else {
            return Err("missing source body".into());
        };
        let ReadableBody::Lines(right) = new.readable_body(renamed) else {
            return Err("missing target body".into());
        };
        Ok(preserved_lines(
            old.name_sites(original),
            left,
            right,
            &renamed.name,
        ))
    }

    #[test]
    fn body_comparison_replaces_only_code_identifiers() -> Result<(), Box<dyn Error>> {
        for (body, name, replacement, count) in [
            ("    \"original\"", "original", "renamed", 0),
            ("    'a'", "a", "b", 0),
            ("    r#\"original\"#", "original", "renamed", 0),
            ("    // original", "original", "renamed", 0),
            ("    /*\noriginal\n    */", "original", "renamed", 2),
        ] {
            let before = format!("fn {name}() {{\n{body}\n}}\n");
            let after = before.replace(name, replacement);
            assert_eq!(preserved(&before, &after)?, count, "{body}");
        }
        let before = "fn original() {\n    original(); // original\n    \"original\";\n}\n";
        let after = before.replace("original()", "renamed()");
        assert_eq!(preserved(before, &after)?, 2);
        Ok(())
    }

    #[test]
    fn const_generic_braces_do_not_define_item_bodies() -> Result<(), Box<dyn Error>> {
        let field = "    selected: [u32; N],";
        for (header, line) in [
            ("struct Original<const N: usize = { 1 }>", field),
            (
                "struct Original<const N: usize = { 1 }> where [u8; { 2 }]: Sized",
                field,
            ),
            (
                "fn original<const N: usize>() -> [u8; { 1 }]",
                "    build()",
            ),
        ] {
            let source = format!("{header} {{\n{line}\n}}\n");
            let target = source
                .replace("Original", "Renamed")
                .replace("original", "renamed");
            let old = DeclarationFile::from(source.as_str());
            let new = DeclarationFile::from(target.as_str());
            let item = &old.items()[0];
            let ReadableBody::Lines(body) = old.readable_body(item) else {
                return Err(format!("missing body for {header}").into());
            };
            assert_eq!(body.lines, [line]);
            assert!(matches!(old.at(2), DeclarationAt::Named(found) if found == item));
            assert_eq!(new.moved_line(&new.items()[0], &old, item, 2), 2);
        }
        for suffix in [";", "([u8; N]);", ""] {
            let source = format!("struct Original<const N: usize = {{ 1 }}>{suffix}");
            let file = DeclarationFile::from(source.as_str());
            assert!(matches!(
                file.readable_body(&file.items()[0]),
                ReadableBody::Unreadable
            ));
        }
        let before = "struct Original<const N: usize = { 1 }> {\n    selected: [u32; N],\n}\n";
        let after = "struct Renamed<const N: usize = { 1 }> {\n    replacement: [u64; N],\n}\n";
        assert_eq!(preserved(before, after)?, 0);
        Ok(())
    }

    #[test]
    fn inline_bodies_exclude_the_header() -> Result<(), Box<dyn Error>> {
        let old = "#[test]\nfn original() { Device::new() }\n";
        let new = "#[test]\nfn renamed() { Total::new() }\n";
        for (source, expected) in [(old, " Device::new() "), (new, " Total::new() ")] {
            let file = DeclarationFile::from(source);
            let ReadableBody::Lines(body) = file.readable_body(&file.items()[0]) else {
                return Err("missing inline body".into());
            };
            assert_eq!(body.lines, [expected]);
        }
        assert_eq!(preserved(old, new)?, 0);
        Ok(())
    }
}
