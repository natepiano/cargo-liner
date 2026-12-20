//! Compare the text, enclosing owners, and declarations of two source sites.

use std::cell::OnceCell;
use std::rc::Rc;

use crate::declarations::DeclarationAt;
use crate::declarations::DeclarationOwner;
use crate::declarations::DeclaredFile;
use crate::declarations::DeclaredItem;
use crate::declarations::ImplMembership;
use crate::enclosing_items;
use crate::enclosing_items::EnclosingItem;
use crate::enclosing_items::OwnerBody;
use crate::enclosing_items::UnreadableItems;
use crate::finding_source::Utf8Source;
use crate::source_lines;
use crate::source_lines::SiteLine;
use crate::source_lines::SourceLines;
use crate::tokenizer;
use crate::unicode_tables::SPACE;

pub(crate) struct SourceSites {
    lines:        Rc<SourceLines>,
    items:        Vec<EnclosingItem>,
    word_lines:   Vec<usize>,
    declarations: Rc<DeclaredFile>,
    body_lines:   OnceCell<Vec<bool>>,
}

impl SourceSites {
    pub(crate) fn read(source: &Utf8Source) -> Result<Self, UnreadableItems> {
        let syntax = source.parsed_syntax();
        let items = enclosing_items::read(&source.lines, &syntax.tokens)?;
        let word_lines = syntax.tokens.iter().map(|token| token.line).collect();
        let declarations = Rc::clone(&syntax.declarations);
        Ok(Self {
            lines: Rc::clone(&source.lines),
            items,
            word_lines,
            declarations,
            body_lines: OnceCell::new(),
        })
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        let item_text = self
            .items
            .iter()
            .map(|item| {
                item.kind.capacity() + strings_bytes(&item.identity) + strings_bytes(&item.header)
            })
            .sum::<usize>();
        let declaration_text = self
            .declarations
            .items
            .iter()
            .map(declaration_heap_bytes)
            .sum::<usize>();
        // Reserve the body line mask before skeleton initializes it.
        let line_count = self.lines.count();
        size_of::<Self>()
            + size_of::<SourceLines>()
            + self.lines.text().len()
            + line_index_bytes(line_count)
            + line_count * size_of::<bool>()
            + self.word_lines.capacity() * size_of::<usize>()
            + self.items.capacity() * size_of::<EnclosingItem>()
            + size_of::<DeclaredFile>()
            + self.declarations.items.capacity() * size_of::<DeclaredItem>()
            + self.declarations.span_storage_bytes()
            + item_text
            + declaration_text
    }

    pub(crate) fn line(&self, number: usize) -> SiteLine<'_> { self.lines().line(number) }

    pub(crate) fn check_owner(&self, line: usize) -> Result<(), UnreadableItems> {
        if self
            .items
            .iter()
            .any(|item| matches!(&item.body, OwnerBody::Unproved(lines) if lines.contains(&line)))
        {
            Err(UnreadableItems::Items)
        } else {
            Ok(())
        }
    }

    fn lines(&self) -> &SourceLines { &self.lines }

    fn owner(&self, line: usize) -> DeclarationAt<'_> {
        self.declarations.at(&self.word_lines, line)
    }

    pub(crate) fn locates_subject(&self, line: usize, subject: &str) -> bool {
        let lines = match self.owner(line) {
            DeclarationAt::Named(owner) => owner.lines(),
            DeclarationAt::Unnamed => {
                let Some(item) = self
                    .enclosing(line)
                    .min_by_key(|item| item.lines.end() - item.lines.start())
                else {
                    return false;
                };
                item.lines.clone()
            },
        };
        let subject = tokenizer::read_with_comments(&subject.chars().collect::<Vec<_>>()).tokens;
        if subject.is_empty() {
            return false;
        }
        let source =
            tokenizer::read_with_comments(&self.lines().slice(lines).chars().collect::<Vec<_>>())
                .tokens;
        source.windows(subject.len()).any(|window| {
            window
                .iter()
                .zip(&subject)
                .all(|(left, right)| left.value == right.value && left.kind == right.kind)
        })
    }

    pub(crate) fn same_owner(
        &self,
        line: usize,
        other: &Self,
        mapped: usize,
    ) -> Result<bool, UnreadableItems> {
        self.check_owner(line)?;
        other.check_owner(mapped)?;
        let old = self.enclosing(line).collect::<Vec<_>>();
        let new = other.enclosing(mapped).collect::<Vec<_>>();
        if old.len() != new.len()
            || !old.iter().zip(new).all(|(left, right)| {
                left.identity == right.identity
                    && left.header == right.header
                    && self.unique(left)
                    && other.unique(right)
            })
        {
            return Ok(false);
        }
        let SiteLine::Text(text) = self.line(line) else {
            return Ok(false);
        };
        let text = trim(text);
        let same = match (self.owner(line), other.owner(mapped)) {
            (DeclarationAt::Named(left), DeclarationAt::Named(right)) => {
                left.same_declaration(right)
                    && left.same_readable_membership(right)
                    && self.declarations.unique(left)
                    && other.declarations.unique(right)
                    && unique_line(
                        source_lines::split_lines(self.lines().slice(left.lines())),
                        text,
                    )
                    && unique_line(
                        source_lines::split_lines(other.lines().slice(right.lines())),
                        text,
                    )
            },
            (DeclarationAt::Unnamed, DeclarationAt::Unnamed) => {
                unique_line(self.lines().lines(), text) && unique_line(other.lines().lines(), text)
            },
            _ => false,
        };
        Ok(same)
    }

    pub(crate) fn same_item(&self, line: usize, other: &Self, mapped: usize) -> bool {
        let same = if let (DeclarationAt::Named(left), DeclarationAt::Named(right)) =
            (self.owner(line), other.owner(mapped))
        {
            left.has_proved_body()
                && self.lines().slice(left.lines()) == other.lines().slice(right.lines())
        } else {
            let mut before = self.enclosing(line).filter(|item| item.kind == "impl");
            let mut after = other.enclosing(mapped).filter(|item| item.kind == "impl");
            let (Some(left), Some(right)) = (before.next(), after.next()) else {
                return false;
            };
            before.next().is_none()
                && after.next().is_none()
                && left.identity == right.identity
                && self.unique(left)
                && other.unique(right)
                && self.lines().slice(left.lines.clone())
                    == other.lines().slice(right.lines.clone())
        };
        same && self.skeleton().eq(other.skeleton())
    }

    fn skeleton(&self) -> impl Iterator<Item = &str> {
        let covered = self.body_lines.get_or_init(|| {
            let mut covered = vec![false; self.lines().count()];
            for item in self
                .declarations
                .items
                .iter()
                .filter(|item| item.has_proved_body())
            {
                let lines = item.lines();
                let end = (*lines.end()).min(covered.len());
                if let Some(range) = covered.get_mut(lines.start() - 1..end) {
                    range.fill(true);
                }
            }
            covered
        });
        self.lines()
            .lines()
            .zip(covered)
            .filter_map(|(line, &covered)| (!covered).then_some(line))
    }

    fn enclosing(&self, line: usize) -> impl Iterator<Item = &EnclosingItem> {
        self.items
            .iter()
            .filter(move |item| item.lines.contains(&line))
    }

    fn unique(&self, item: &EnclosingItem) -> bool {
        self.items
            .iter()
            .filter(|candidate| candidate.identity == item.identity)
            .take(2)
            .count()
            == 1
    }
}

fn declaration_heap_bytes(item: &DeclaredItem) -> usize {
    let owner = match item.owner() {
        DeclarationOwner::Module => 0,
        DeclarationOwner::ImplOrTrait(name) => name.capacity(),
    };
    item.keyword().len()
        + item.name.capacity()
        + owner
        + membership_heap_bytes(item.implemented_trait())
        + membership_heap_bytes(item.implemented_type())
}

fn membership_heap_bytes(membership: &ImplMembership) -> usize {
    match membership {
        ImplMembership::State(_) => 0,
        ImplMembership::Path(path) => strings_bytes(&path.path) + strings_bytes(&path.arguments),
    }
}

fn strings_bytes(strings: &Vec<String>) -> usize {
    strings.capacity() * size_of::<String>() + strings.iter().map(String::capacity).sum::<usize>()
}

/// Bound the capacity of the line index on the pinned toolchain.
fn line_index_bytes(length: usize) -> usize {
    // The Vec starts with four entries and doubles when full.
    if length == 0 {
        return 0;
    }
    length.next_power_of_two().max(4) * size_of::<usize>()
}

pub(crate) fn trim(text: &str) -> &str {
    text.trim_matches(|character| tokenizer::in_table(SPACE, character))
}

pub(crate) fn class_ranges(ranges: &[(u32, u32)]) -> String {
    ranges
        .iter()
        .map(|(first, last)| {
            if first == last {
                format!(r"\x{{{first:x}}}")
            } else {
                format!(r"\x{{{first:x}}}-\x{{{last:x}}}")
            }
        })
        .collect()
}

fn unique_line<'a>(lines: impl Iterator<Item = &'a str>, text: &str) -> bool {
    lines.filter(|line| trim(line) == text).take(2).count() == 1
}

#[cfg(test)]
mod tests {
    mod continuations;
    mod function_pointers;

    use super::SourceSites;
    use crate::enclosing_items::OwnerBody;
    use crate::enclosing_items::OwnerHeader;
    use crate::enclosing_items::UnreadableItems;
    use crate::finding_source::Utf8Source;
    use crate::retained_reads::RetainedReads;

    const LINES: usize = 4096;

    type TestResult<T> = Result<T, UnreadableItems>;

    #[test]
    fn rename_headers_and_bodies_have_separate_proofs() -> TestResult<()> {
        for expression in ["async move { 1 }", "|| -> usize { 1 }"] {
            for (name, tail) in [("g", ""), ("label", " map(|g| g + 1)")] {
                let source = format!(
                    "// Header remains readable.\nfn {name}() {{ let task = {expression};{tail} }}\n"
                );
                let sites = SourceSites::read(&Utf8Source::new(source))?;
                let [item] = sites.items.as_slice() else {
                    return Err(UnreadableItems::Items);
                };
                assert!(matches!(item.header_tokens, OwnerHeader::Proved { .. }));
                assert!(matches!(item.body, OwnerBody::Unproved(_)));
                assert!(sites.check_owner(2).is_err());
            }
        }
        let sites =
            SourceSites::read(&Utf8Source::new("fn label() { map(|g| g + 1) }".to_owned()))?;
        let [item] = sites.items.as_slice() else {
            return Err(UnreadableItems::Items);
        };
        assert!(matches!(&item.body, OwnerBody::Proved(tokens) if !tokens.is_empty()));
        let header = "fn g(value: impl Trait { fn hidden() {} }) {}\n";
        let sites = SourceSites::read(&Utf8Source::new(header.to_owned()))?;
        let [item] = sites.items.as_slice() else {
            return Err(UnreadableItems::Items);
        };
        assert!(matches!(item.header_tokens, OwnerHeader::Unproved));
        Ok(())
    }

    #[test]
    fn unreadable_siblings_leave_known_owners_intact() -> TestResult<()> {
        for (source, line) in [
            (
                "fn unreadable() {\n    unknown::<T> fn hidden() {}\n}\nfn work() {\n    let old = 791;\n}\n",
                5,
            ),
            (
                "mod container {\n    fn unreadable() { unknown::<T> fn hidden() {} }\n    fn work() {\n        let old = 791;\n    }\n}\n",
                4,
            ),
        ] {
            let old = SourceSites::read(&Utf8Source::new(source.to_owned()))?;
            let new = SourceSites::read(&Utf8Source::new(format!("// heading\n{source}")))?;
            assert!(old.same_owner(line, &new, line + 1)?, "{source}");
            assert!(old.check_owner(2).is_err(), "{source}");
            if line == 5 {
                let mut owners = old.enclosing(line);
                let owner = owners.next().ok_or(UnreadableItems::Items)?;
                assert_eq!(owner.identity, ["fn work"]);
                assert!(owners.next().is_none());
            }
        }
        Ok(())
    }

    fn assert_continuation(expression: &str) -> TestResult<()> {
        let source = format!("fn container() {{ {expression} fn nested() {{}} }}");
        let sites = SourceSites::read(&Utf8Source::new(source))?;
        assert!(
            sites
                .items
                .iter()
                .any(|item| item.identity == ["fn container", "fn nested"]),
            "{expression}"
        );
        assert_unproved_owner(&format!(
            "fn container() {{ {expression} unknown::<T> fn hidden() {{}} }}"
        ));
        Ok(())
    }

    #[test]
    fn refuses_wrong_qualifier_order_or_visibility() {
        for prefix in [
            "unsafe async",
            "async const",
            r#"extern "C" unsafe"#,
            "pub(unknown)",
            "safe",
            "auto",
        ] {
            assert_unproved_owner(&format!("fn container() {{ {prefix} fn work() {{}} }}"));
        }
    }

    #[test]
    fn every_item_keyword_requires_closed_qualifiers() -> TestResult<()> {
        for item in [
            "fn work() {}",
            "struct Work {}",
            "enum Work {}",
            "union Work { a: u8 }",
            "trait Work {}",
            "impl Work {}",
            "mod work {}",
            "type Work = u8;",
            "const WORK: u8 = 1;",
            "static WORK: u8 = 1;",
            "macro_rules! work { () => {} }",
            "use crate::Work;",
            "extern crate work;",
        ] {
            let source = format!("fn container() {{ {item} }}");
            let sites = SourceSites::read(&Utf8Source::new(source))?;
            assert!(sites.items.len() > 1, "{item}");
            assert_unproved_owner(&format!("fn container() {{ unknown::<T> {item} }}"));
        }
        Ok(())
    }

    #[test]
    fn macro_bodies_refuse_owner_comparison() -> TestResult<()> {
        let source = "macro_rules! identity {\n    ($x:expr) => { $x };\n}\nfn work() {\n    let old = 791;\n}\n";
        let old = SourceSites::read(&Utf8Source::new(source.to_owned()))?;
        let new = SourceSites::read(&Utf8Source::new(format!("// heading\n{source}")))?;
        assert!(old.same_owner(2, &new, 3).is_err());
        let plain = "macro_rules! item { () => { fn work() {} } }";
        let sites = SourceSites::read(&Utf8Source::new(plain.to_owned()))?;
        assert!(sites.check_owner(1).is_err());
        Ok(())
    }

    fn assert_expression_readable(expression: &str) {
        let source = Utf8Source::new(format!("fn work() {{ {expression} }}"));
        assert!(SourceSites::read(&source).is_ok(), "{expression}");
    }

    #[test]
    fn expression_qualifiers_do_not_hide_items() {
        for expression in [
            "async { x };",
            "unsafe { x };",
            "const { x };",
            "async move || x;",
            "async unsafe { x };",
            "const move || x;",
            "default;",
            "safe;",
            "auto;",
        ] {
            assert_expression_readable(expression);
        }
    }

    #[test]
    fn weak_item_names_remain_expressions() {
        for expression in ["let union = 1;", "return union;", "macro_rules();"] {
            assert_expression_readable(expression);
        }
    }

    #[test]
    fn refuses_reserved_keywords_at_statement_boundaries() {
        for word in [
            "abstract", "become", "do", "final", "override", "priv", "typeof", "unsized", "virtual",
        ] {
            assert_unproved_owner(&format!("fn work() {{ {word} x; }}"));
        }
    }

    #[test]
    fn closed_qualifiers_record_nested_functions() -> Result<(), UnreadableItems> {
        for prefix in [
            "",
            "#[cfg(test)]",
            "/// Documentation\n",
            "pub",
            "pub(crate)",
            "pub(self)",
            "pub(super)",
            "pub(in crate::nested)",
            "default",
            "const",
            "async",
            "unsafe",
            "extern",
            r#"extern "C""#,
            r#"#[allow(dead_code)] pub(in self::nested) default const async unsafe extern "C""#,
        ] {
            let source = format!("fn container() {{\n{prefix} fn work() {{}}\n}}\n");
            let sites = SourceSites::read(&Utf8Source::new(source))?;
            assert!(
                sites
                    .items
                    .iter()
                    .any(|item| item.identity == ["fn container", "fn work"]),
                "{prefix}"
            );
            let hidden = format!("fn container() {{ unknown::<T> {prefix} fn work() {{}} }}");
            assert_unproved_owner(&hidden);
        }
        Ok(())
    }

    #[test]
    fn parameter_owner_depends_on_the_signature_but_not_the_body() -> Result<(), UnreadableItems> {
        let source = "fn work(\n    item: &ImplItem,\n) -> bool { inspect(item) }\n";
        let original = SourceSites::read(&Utf8Source::new(source.to_owned()))?;
        for changed in [
            source.replace("-> bool", "-> SurfaceReferenceMatch"),
            source.replace("&ImplItem", "&mut ImplItem"),
        ] {
            let sites = SourceSites::read(&Utf8Source::new(changed))?;
            assert!(!original.same_owner(2, &sites, 2)?);
        }
        let body = source.replace("inspect(item)", "consume(item)");
        let sites = SourceSites::read(&Utf8Source::new(body))?;
        assert!(original.same_owner(2, &sites, 2)?);
        Ok(())
    }

    fn assert_unproved_owner(source: &str) {
        if let Ok(sites) = SourceSites::read(&Utf8Source::new(source.to_owned())) {
            assert!(
                (1..=source.lines().count()).any(|line| sites.check_owner(line).is_err()),
                "{source}"
            );
        }
    }

    fn assert_hidden_item_refused(item: &str) {
        for prefix in [
            "unrecognized",
            r#"unrecognized pub(crate) const unsafe extern "C""#,
            "async unrecognized",
        ] {
            assert_unproved_owner(&format!("fn container() {{ {prefix} {item} }}"));
        }
    }

    #[test]
    fn refuses_fn_behind_qualifier() { assert_hidden_item_refused("fn work() {}"); }

    #[test]
    fn refuses_struct_behind_qualifier() { assert_hidden_item_refused("struct Work { a: u8 }"); }

    #[test]
    fn refuses_enum_behind_qualifier() { assert_hidden_item_refused("enum Work { A }"); }

    #[test]
    fn refuses_trait_behind_qualifier() { assert_hidden_item_refused("trait Work {}"); }

    #[test]
    fn refuses_impl_behind_qualifier() { assert_hidden_item_refused("impl Work {}"); }

    #[test]
    fn refuses_mod_behind_qualifier() { assert_hidden_item_refused("mod work {}"); }

    #[test]
    fn refuses_static_behind_qualifier() { assert_hidden_item_refused("static WORK: u8 = 1;"); }

    #[test]
    fn refuses_type_behind_qualifier() { assert_hidden_item_refused("type Work = u8;"); }

    #[test]
    fn refuses_use_behind_qualifier() { assert_hidden_item_refused("use crate::Work;"); }

    #[test]
    fn refuses_hidden_extern() { assert_hidden_item_refused(r#"extern "C" { fn work(); }"#); }

    #[test]
    fn refuses_hidden_const() { assert_hidden_item_refused("const WORK: u8 = 1;"); }

    #[test]
    fn refuses_hidden_union() { assert_hidden_item_refused("union Work { a: u8 }"); }

    #[test]
    fn refuses_hidden_macro() { assert_hidden_item_refused("macro_rules! work { () => {} }"); }

    fn assert_macro_prefix_refused(prefix: &str) {
        let source = format!(
            "macro_rules! declarations {{ () => {{ {prefix} fn first() {{ fn work() {{}} }} }}; }}"
        );
        assert_unproved_owner(&source);
    }

    #[test]
    fn refuses_dollar_visibility_prefix() { assert_macro_prefix_refused("$vis"); }

    #[test]
    fn refuses_unknown_qualifier_chain() {
        assert_macro_prefix_refused(r#"unrecognized another pub(crate) unsafe extern "C""#);
    }

    #[test]
    fn refuses_two_identifier_prefix() { assert_macro_prefix_refused("alpha beta"); }

    #[test]
    fn refuses_macro_fragment_prefix() { assert_macro_prefix_refused("$name:ident"); }

    #[test]
    fn refuses_path_prefix() { assert_macro_prefix_refused("unknown::modifier"); }

    #[test]
    fn refuses_unrecognized_expression_start() {
        for expression in [
            "@ unknown;",
            "# unknown;",
            "= unknown;",
            "=> unknown;",
            "$name:ident;",
        ] {
            assert_unproved_owner(&format!("fn work() {{ {expression} }}"));
        }
    }

    #[test]
    fn blank_line_indexes_count_toward_the_site_proof_budget() -> Result<(), UnreadableItems> {
        let blank = "\n".repeat(LINES - 1);
        let old = Utf8Source::new(format!("{blank}fn old() {{}}\n"));
        let new = Utf8Source::new(format!("{blank}fn new() {{}}\n"));
        let old_proof = SourceSites::read(&old)?;
        let new_proof = SourceSites::read(&new)?;
        let old_bytes = old_proof.retained_bytes();
        let new_bytes = new_proof.retained_bytes();
        let index_bytes = LINES * size_of::<usize>();
        let minimum = old.lines.text().len() + index_bytes;
        assert!(old_bytes >= minimum);
        assert!(old_bytes < minimum + index_bytes);

        let mut proofs = RetainedReads::new(2 * minimum - 1);
        proofs.keep("old", old_proof, old_bytes);
        proofs.keep("new", new_proof, new_bytes);
        assert!(proofs.get("old").is_none());
        assert!(proofs.get("new").is_some());
        Ok(())
    }
}
