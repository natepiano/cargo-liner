//! Prove that the child site of a renamed declaration survived.

use std::collections::HashMap;
use std::hash::Hash;
use std::ops::Range;

use crate::declaration_source::DeclarationFile;
use crate::declarations::DeclaredItem;
use crate::declarations::ItemBody;
use crate::same_declaration::Declaration;
use crate::source_sites;
use crate::tokenizer;
use crate::word_syntax;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SiteKind {
    Header,
    Statement,
    NamedChild,
    Unreadable,
}

pub(crate) enum ChildSite {
    OwnerHeader,
    Retained(usize),
    Unproved,
}

enum BindingAt<'a, 'b> {
    Binding(&'b LocalBinding<'a>),
    NoBinding,
    Unreadable,
}

struct LocalBinding<'a> {
    name:    &'a str,
    line:    usize,
    scope:   Vec<usize>,
    closure: BindingClosure<'a>,
}

#[derive(Clone, PartialEq, Eq)]
enum BindingClosure<'a> {
    None,
    Parameter {
        ordinal: usize,
        header:  &'a [String],
        origin:  ClosureOrigin<'a>,
    },
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum ClosureOrigin<'a> {
    Initializer(&'a str),
    CallArgument { callee: &'a [String], index: usize },
    Unproved,
}

#[derive(PartialEq, Eq)]
struct BlockSignature<'a> {
    ordinal: usize,
    header:  &'a [String],
}

struct LocalBindings<'a> {
    bindings:   Vec<LocalBinding<'a>>,
    signatures: HashMap<usize, BlockSignature<'a>>,
}

pub(crate) fn prove(
    before: &DeclarationFile,
    owner: &DeclaredItem,
    line: usize,
    after: &DeclarationFile,
    target_declaration: &Declaration,
) -> ChildSite {
    let old_bindings = LocalBindings::read(before, owner);
    let mut targets = after
        .items()
        .iter()
        .filter(|item| target_declaration.matches(item));
    match old_bindings.at(before, line) {
        BindingAt::Unreadable => ChildSite::Unproved,
        BindingAt::Binding(binding) => {
            let Some(target) = targets.next() else {
                return ChildSite::Unproved;
            };
            if targets.next().is_some() {
                return ChildSite::Unproved;
            }
            let new_bindings = LocalBindings::read(after, target);
            let mut children = new_bindings
                .bindings
                .iter()
                .filter(|child| child.name == binding.name);
            let Some(child) = children.next() else {
                return ChildSite::Unproved;
            };
            if children.next().is_none()
                && child.closure == binding.closure
                && child.scope.len() == binding.scope.len()
                && old_bindings.scope(binding).eq(new_bindings.scope(child))
            {
                ChildSite::Retained(child.line)
            } else {
                ChildSite::Unproved
            }
        },
        BindingAt::NoBinding => {
            let kind = site_kind(before, owner, line);
            if kind == SiteKind::Header {
                return ChildSite::OwnerHeader;
            }
            let Some(target) = targets.next() else {
                return ChildSite::Unproved;
            };
            if targets.next().is_some() {
                return ChildSite::Unproved;
            }
            prove_kept_line(before, owner, line, after, target, kind)
        },
    }
}

fn prove_kept_line(
    before: &DeclarationFile,
    old: &DeclaredItem,
    line: usize,
    after: &DeclarationFile,
    item: &DeclaredItem,
    kind: SiteKind,
) -> ChildSite {
    let text = source_sites::trim(before.line_text(line));
    if text.is_empty() {
        return ChildSite::Unproved;
    }
    let source = (old.keyword_line() + 1)..*old.lines().end();
    let target = (item.keyword_line() + 1)..*item.lines().end();
    if !source
        .clone()
        .filter(|&number| source_sites::trim(before.line_text(number)) == text)
        .eq([line])
    {
        return ChildSite::Unproved;
    }
    let mut matches = target
        .clone()
        .filter(|&number| source_sites::trim(after.line_text(number)) == text);
    let Some(target_line) = matches.next() else {
        return ChildSite::Unproved;
    };
    if matches.next().is_some() || site_kind(after, item, target_line) != kind {
        return ChildSite::Unproved;
    }
    if kind == SiteKind::Statement {
        return ChildSite::Retained(target_line);
    }
    if kind != SiteKind::NamedChild
        || target_line - item.keyword_line() != line - old.keyword_line()
    {
        return ChildSite::Unproved;
    }
    let Some((name, tail)) = named_child(text) else {
        return ChildSite::Unproved;
    };
    if tail.is_empty() || tail.contains(';') {
        return ChildSite::Unproved;
    }
    if source
        .filter(|&number| {
            named_child(before.line_text(number)).is_some_and(|(other, _)| other == name)
        })
        .eq([line])
        && target
            .filter(|&number| {
                named_child(after.line_text(number)).is_some_and(|(other, _)| other == name)
            })
            .eq([target_line])
    {
        ChildSite::Retained(target_line)
    } else {
        ChildSite::Unproved
    }
}

fn named_child(line: &str) -> Option<(&str, &str)> {
    let text = source_sites::trim(line);
    let after_visibility = text.strip_prefix("pub").and_then(|rest| {
        let rest = if let Some(scope) = rest.strip_prefix('(') {
            scope.split_once(')')?.1
        } else {
            rest
        };
        let name = rest.trim_start_matches(tokenizer::python_space);
        (name.len() < rest.len()).then_some(name)
    });
    after_visibility
        .and_then(child_name_and_tail)
        .or_else(|| child_name_and_tail(text))
}

fn child_name_and_tail(text: &str) -> Option<(&str, &str)> {
    if !text.starts_with(|character: char| character.is_ascii_alphabetic() || character == '_') {
        return None;
    }
    let end = text
        .find(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .unwrap_or(text.len());
    let (name, tail) = text.split_at(end);
    Some((
        name,
        tail.trim_start_matches(tokenizer::python_space)
            .strip_prefix(':')?,
    ))
}

fn site_kind(file: &DeclarationFile, item: &DeclaredItem, line: usize) -> SiteKind {
    if !item.lines().contains(&line) {
        return SiteKind::Unreadable;
    }
    if line <= item.keyword_line() {
        return SiteKind::Header;
    }
    let ItemBody::Braced(body) = file.body(item) else {
        return SiteKind::Unreadable;
    };
    if body.close >= file.words().len() {
        return SiteKind::Unreadable;
    }
    if line <= file.word_line(body.open) {
        SiteKind::NamedChild
    } else if line >= file.word_line(body.close) {
        SiteKind::Unreadable
    } else if item.keyword() == "fn" {
        SiteKind::Statement
    } else {
        SiteKind::NamedChild
    }
}

impl<'a> LocalBindings<'a> {
    fn read(file: &'a DeclarationFile, owner: &DeclaredItem) -> Self {
        let mut result = Self {
            bindings:   Vec::new(),
            signatures: HashMap::new(),
        };
        let ItemBody::Braced(body) = file.body(owner) else {
            return result;
        };
        let words = file.words();
        let mut blocks = Vec::new();
        let mut block_orders = HashMap::new();
        let mut closures = HashMap::new();
        let mut origins = HashMap::new();
        let mut next_closure = body.open;
        let end = body.close.min(words.len());
        for index in body.open..end {
            let token = word_syntax::word(words, index);
            if token == "{" {
                if let Some(&parent) = blocks.last() {
                    let ordinal = take_ordinal(&mut block_orders, parent);
                    let mut start = index;
                    while start > parent + 1
                        && !matches!(word_syntax::word(words, start - 1), ";" | "{" | "}")
                    {
                        start -= 1;
                    }
                    result.signatures.insert(
                        index,
                        BlockSignature {
                            ordinal,
                            header: &words[start..index],
                        },
                    );
                }
                blocks.push(index);
            } else if token == "}" {
                let _ = blocks.pop();
            }
            if token == "let" {
                let name = index + 1 + usize::from(word_syntax::word(words, index + 1) == "mut");
                if word_syntax::identifier(word_syntax::word(words, name))
                    && matches!(word_syntax::word(words, name + 1), "=" | ":")
                {
                    result.bindings.push(LocalBinding {
                        name:    word_syntax::word(words, name),
                        line:    file.word_line(name),
                        scope:   blocks.clone(),
                        closure: BindingClosure::None,
                    });
                }
            }
            if matches!(token, "|" | "||")
                && index >= next_closure
                && index > 0
                && matches!(
                    word_syntax::word(words, index - 1),
                    "move" | "=" | "(" | ","
                )
                && let Some(&block) = blocks.last()
            {
                let ordinal = take_ordinal(&mut closures, blocks.clone());
                let closure_end = if token == "|" {
                    (index + 1..end)
                        .find(|&cursor| word_syntax::word(words, cursor) == "|")
                        .unwrap_or(index)
                } else {
                    index
                };
                let start = index - usize::from(word_syntax::word(words, index - 1) == "move");
                let origin = closure_context(words, block, start);
                let _ = take_ordinal(&mut origins, (blocks.clone(), origin.clone()));
                let closure = BindingClosure::Parameter {
                    ordinal,
                    header: &words[start..=closure_end],
                    origin,
                };
                result.add_closure_parameters(file, index + 1..closure_end, &blocks, &closure);
                next_closure = closure_end + 1;
            }
        }
        for binding in &mut result.bindings {
            if let BindingClosure::Parameter { origin, .. } = &mut binding.closure
                && origins.get(&(binding.scope.clone(), origin.clone())) != Some(&1)
            {
                *origin = ClosureOrigin::Unproved;
            }
        }
        result
    }

    fn add_closure_parameters(
        &mut self,
        file: &'a DeclarationFile,
        parameters: Range<usize>,
        scope: &[usize],
        closure: &BindingClosure<'a>,
    ) {
        let words = file.words();
        if parameters.clone().any(|cursor| {
            let token = word_syntax::word(words, cursor);
            token != "," && !word_syntax::identifier(token)
        }) {
            return;
        }
        for cursor in parameters.filter(|&cursor| word_syntax::word(words, cursor) != ",") {
            self.bindings.push(LocalBinding {
                name:    word_syntax::word(words, cursor),
                line:    file.word_line(cursor),
                scope:   scope.to_vec(),
                closure: closure.clone(),
            });
        }
    }

    fn at<'b>(&'b self, file: &DeclarationFile, line: usize) -> BindingAt<'a, 'b> {
        let mut bindings = self.bindings.iter().filter(|binding| binding.line == line);
        if let Some(binding) = bindings.next() {
            if bindings.next().is_some()
                || matches!(
                    binding.closure,
                    BindingClosure::Parameter {
                        origin: ClosureOrigin::Unproved,
                        ..
                    }
                )
            {
                return BindingAt::Unreadable;
            }
            return BindingAt::Binding(binding);
        }
        let text: Vec<_> = file.line_text(line).chars().collect();
        if tokenizer::read_with_comments(&text)
            .tokens
            .iter()
            .any(|token| matches!(token.value.as_str(), "let" | "|"))
        {
            BindingAt::Unreadable
        } else {
            BindingAt::NoBinding
        }
    }

    fn scope(&self, binding: &LocalBinding<'a>) -> impl Iterator<Item = &BlockSignature<'a>> {
        binding
            .scope
            .iter()
            .skip(1)
            .filter_map(move |index| self.signatures.get(index))
    }
}

fn take_ordinal<K: Eq + Hash>(orders: &mut HashMap<K, usize>, key: K) -> usize {
    let next = orders.entry(key).or_default();
    let ordinal = *next;
    *next += 1;
    ordinal
}

fn closure_context(words: &[String], block: usize, start: usize) -> ClosureOrigin<'_> {
    let mut stack = Vec::new();
    let mut statement = block + 1;
    for cursor in block + 1..start {
        match word_syntax::word(words, cursor) {
            "(" | "[" | "{" => stack.push(cursor),
            close @ (")" | "]" | "}") => {
                if stack
                    .pop()
                    .is_none_or(|opening| !paired(word_syntax::word(words, opening), close))
                {
                    return ClosureOrigin::Unproved;
                }
                if close == "}" && stack.is_empty() && word_syntax::word(words, statement) != "let"
                {
                    statement = cursor + 1;
                }
            },
            ";" if stack.is_empty() => statement = cursor + 1,
            _ => {},
        }
    }
    let prefix = &words[statement..start];
    if word_syntax::word(prefix, 0) == "let" {
        let name = 1 + usize::from(word_syntax::word(prefix, 1) == "mut");
        if !word_syntax::identifier(word_syntax::word(prefix, name)) || name + 1 >= prefix.len() {
            return ClosureOrigin::Unproved;
        }
        match word_syntax::word(prefix, name + 1) {
            "=" => return ClosureOrigin::Initializer(word_syntax::word(prefix, name)),
            ":" => {
                let Some(assignment) = type_assignment(prefix, name + 2) else {
                    return ClosureOrigin::Unproved;
                };
                if word_syntax::word(prefix, assignment) == "=" {
                    return ClosureOrigin::Initializer(word_syntax::word(prefix, name));
                }
            },
            _ => {},
        }
    }
    let Some(&opening) = stack.last() else {
        return ClosureOrigin::Unproved;
    };
    if opening == 0
        || word_syntax::word(words, opening) != "("
        || !word_syntax::identifier(word_syntax::word(words, opening - 1))
        || !matches!(word_syntax::word(words, start - 1), "(" | ",")
    {
        return ClosureOrigin::Unproved;
    }
    let mut callee = opening - 1;
    while callee >= 2
        && matches!(word_syntax::word(words, callee - 1), "::" | ".")
        && word_syntax::identifier(word_syntax::word(words, callee - 2))
    {
        callee -= 2;
    }
    let mut index = 0;
    let mut cursor = opening + 1;
    while cursor < start {
        match word_syntax::word(words, cursor) {
            "(" | "[" | "{" => cursor = word_syntax::closing(words, cursor),
            "," => index += 1,
            _ => {},
        }
        cursor += 1;
    }
    ClosureOrigin::CallArgument {
        callee: &words[callee..opening],
        index,
    }
}

fn type_assignment(prefix: &[String], start: usize) -> Option<usize> {
    let mut brackets = Vec::new();
    let mut cursor = start;
    while cursor < prefix.len() {
        match word_syntax::word(prefix, cursor) {
            "=" if brackets.is_empty() => break,
            opening @ ("(" | "[" | "{" | "<") => brackets.push(opening),
            close @ (")" | "]" | "}" | ">") if !paired(brackets.pop()?, close) => return None,
            _ => {},
        }
        cursor += 1;
    }
    (brackets.is_empty() && cursor != start).then_some(cursor)
}

const fn paired(open: &str, close: &str) -> bool {
    matches!(
        (open.as_bytes(), close.as_bytes()),
        (b"(", b")") | (b"[", b"]") | (b"{", b"}") | (b"<", b">")
    )
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::BindingAt;
    use super::BindingClosure;
    use super::ClosureOrigin;
    use super::LocalBindings;
    use super::SiteKind;
    use super::site_kind;
    use crate::declaration_source::DeclarationFile;

    #[test]
    fn declaration_site_kinds_distinguish_headers_children_and_statements() {
        let file = DeclarationFile::from(HEADER_SOURCE);
        for (item, line, kind) in [
            (0, 1, SiteKind::Header),
            (0, 2, SiteKind::Header),
            (0, 3, SiteKind::NamedChild),
            (0, 5, SiteKind::Statement),
            (1, 8, SiteKind::NamedChild),
            (2, 11, SiteKind::NamedChild),
            (0, 8, SiteKind::Unreadable),
        ] {
            assert!(
                site_kind(&file, &file.items()[item], line) == kind,
                "{line}"
            );
        }
    }

    fn compare_scopes(
        source: &str,
        line: usize,
        target: &str,
        mapped: usize,
        same: bool,
    ) -> Result<(), Box<dyn Error>> {
        let old = DeclarationFile::from(source);
        let new = DeclarationFile::from(target);
        let before = LocalBindings::read(&old, &old.items()[0]);
        let after = LocalBindings::read(&new, &new.items()[0]);
        let parameter = before
            .bindings
            .iter()
            .find(|binding| binding.line == line && binding.name == "answers")
            .ok_or("missing source parameter")?;
        let retained = after
            .bindings
            .iter()
            .find(|binding| binding.line == mapped && binding.name == "answers")
            .ok_or("missing destination parameter")?;
        assert!(matches!(
            parameter.closure,
            BindingClosure::Parameter { .. }
        ));
        assert!(matches!(retained.closure, BindingClosure::Parameter { .. }));
        let equal = parameter.closure == retained.closure
            && before.scope(parameter).eq(after.scope(retained));
        assert_eq!(equal, same, "{target}");
        Ok(())
    }

    #[test]
    fn closure_scope_tracks_the_parameter_owner() -> Result<(), Box<dyn Error>> {
        let source = TWO_CLOSURES;
        let renamed = source.replace("original", "renamed");
        let moved = renamed
            .replace("answers", "removed")
            .replace("other", "answers");
        let changed = source.replace("consume(move |answers|", "consume(|answers|");
        let inserted = source.replace(
            "    consume(move |answers|",
            "    consume(|| 0);\n    consume(move |answers|",
        );
        for (target, line, same) in [
            (renamed, 4, true),
            (moved, 7, false),
            (changed, 4, false),
            (inserted, 5, false),
        ] {
            compare_scopes(source, 4, &target, line, same)?;
        }
        Ok(())
    }

    fn assert_unreadable(source: &str, line: usize) {
        let file = DeclarationFile::from(source);
        let bindings = LocalBindings::read(&file, &file.items()[0]);
        assert!(matches!(bindings.at(&file, line), BindingAt::Unreadable));
    }

    #[test]
    fn typed_initializers_keep_the_closure_context() -> Result<(), Box<dyn Error>> {
        for annotation in [
            "handler: fn(u32)",
            "mut handler: fn(u32)",
            "handler: Box<dyn Fn([u32; 2]) -> Option<Vec<u32>>>",
            "handler: Handler<{ 1 }, [u32; 2]>",
        ] {
            let source = TYPED.replace("ANNOTATION", annotation);
            let target = source.replace("fn original", "fn renamed");
            for text in [&source, &target] {
                let file = DeclarationFile::from(text.as_str());
                let bindings = LocalBindings::read(&file, &file.items()[0]);
                let BindingAt::Binding(binding) = bindings.at(&file, 5) else {
                    return Err(format!("missing parameter for {annotation}").into());
                };
                assert!(matches!(
                    binding.closure,
                    BindingClosure::Parameter {
                        origin: ClosureOrigin::Initializer("handler"),
                        ..
                    }
                ));
            }
            compare_scopes(&source, 5, &target, 5, true)?;
        }
        for annotation in [
            "handler:",
            "handler: Handler<u32",
            "handler: Handler<[u32; 2)>",
        ] {
            let source = format!(
                "fn owner() {{\n    let {annotation} =\n        move |answers| {{}};\n}}\n"
            );
            assert_unreadable(&source, 3);
        }
        Ok(())
    }

    #[test]
    fn deleted_closure_parameters_do_not_transfer_to_other_calls() -> Result<(), Box<dyn Error>> {
        let shifted = TWO_CALLS.replace("first(move", "first(input, move");
        for target in [SURVIVOR, &shifted] {
            compare_scopes(TWO_CALLS, 4, target, 4, false)?;
        }
        let ambiguous = SURVIVOR.replace("    common_three();", "    second(move |other| {});");
        assert_unreadable(&ambiguous, 4);
        let bound = "fn owner() {\n    let handler = move |answers| {};\n}\n";
        compare_scopes(bound, 2, &bound.replace("handler", "different"), 2, false)
    }

    #[test]
    fn retained_closure_scope_excludes_changed_call_arguments() -> Result<(), Box<dyn Error>> {
        compare_scopes(ORIGINAL_CALL, 27, RETAINED_CALL, 32, true)
    }

    #[test]
    fn local_children_keep_their_coordinates() {
        let file = DeclarationFile::from(LOCAL_SOURCE);
        let bindings = LocalBindings::read(&file, &file.items()[0]);
        assert_eq!(
            bindings
                .bindings
                .iter()
                .map(|binding| (binding.name, binding.line))
                .collect::<Vec<_>>(),
            [("rows", 3), ("answers", 4)]
        );
        assert!(matches!(bindings.at(&file, 5), BindingAt::NoBinding));
    }

    const HEADER_SOURCE: &str = r"#[test]
fn original(
    input: u32,
) -> u32 {
    input + 1
}
struct Original {
    selected: u32,
}
enum Choice {
    Selected,
}
";

    const TWO_CLOSURES: &str = r"fn original() {
    common_one();
    common_two();
    consume(move |answers| {
        first(answers);
    });
    consume(move |other| {
        second(other);
    });
    common_three();
    common_four();
}
";

    const TYPED: &str = r"fn original() {
    common_one();
    common_two();
    let ANNOTATION =
        move |answers| {
            consume(answers);
        };
    common_three();
    common_four();
}
";

    const TWO_CALLS: &str = r"fn original() {
    common_one();
    common_two();
    first(move |answers| {
        consume(answers);
    });
    second(move |other| {
        consume(other);
    });
    common_three();
    common_four();
}
";

    const SURVIVOR: &str = r"fn renamed() {
    common_one();
    common_two();
    second(move |answers| {
        consume(answers);
    });
    common_three();
    common_four();
}
";

    const ORIGINAL_CALL: &str = r#"    fn uncached_completed_rows_arrive_before_hierarchy_discovery_is_released() {
        struct GatedHierarchy {
            entered: Sender<()>,
            release: Mutex<Receiver<()>>,
        }
        impl HierarchyRunner for GatedHierarchy {
            fn run(&self, _: &str, _: Duration) -> Result<HierarchyEdges, HierarchyError> {
                self.entered.send(()).expect("signal discovery");
                self.release
                    .lock()
                    .expect("release lock")
                    .recv()
                    .expect("release discovery");
                Err(HierarchyError::TimedOut)
            }
        }
        let (entered, waiting) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let expected = vec![session_row("worker", 2)];
        let rows = expected.clone();
        let updates = spawn_with_test_source(
            HierarchyCommand::new(HierarchySource::Command("fixture".to_string())),
            Arc::new(GatedHierarchy {
                entered,
                release: Mutex::new(released),
            }),
            move |answers| {
                answers
                    .publish(ScanStage::Completed, rows.clone())
                    .expect("publish completion");
            },
        );
        waiting
            .recv_timeout(Duration::from_millis(200))
            .expect("discovery starts");
        let early = updates.try_recv();
        release
            .send(())
            .expect("release discovery before assertions");
        assert_eq!(
            early.expect("uncached completed rows precede discovery"),
            CensusUpdate::Local {
                rows:      expected.clone(),
                hierarchy: HierarchyEdges::default().into(),
                stage:     ScanStage::Classified,
            }
        );
        assert_eq!(
            updates
                .recv_timeout(Duration::from_millis(200))
                .expect("failed discovery answers"),
            noted(expected, HierarchyNotice::Failed(HierarchyError::TimedOut))
        );
    }
"#;

    const RETAINED_CALL: &str = r#"    fn uncached_first_publication_respects_its_budget_and_holds_claude_rows() {
        struct GatedHierarchy {
            entered: Sender<()>,
            release: Mutex<Receiver<()>>,
        }
        impl HierarchyRunner for GatedHierarchy {
            fn run(&self, _: &str, _: Duration) -> Result<HierarchyEdges, HierarchyError> {
                self.entered.send(()).expect("signal discovery");
                self.release
                    .lock()
                    .expect("release lock")
                    .recv()
                    .expect("release discovery");
                Err(HierarchyError::TimedOut)
            }
        }
        let (entered, waiting) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let expected = vec![session_row("worker", 2)];
        let rows = expected.clone();
        let budget = HIERARCHY_FIRST_PUBLISH_BUDGET / 100;
        let deadline = budget + HIERARCHY_FIRST_PUBLISH_BUDGET / 5;
        let (finish, details) = mpsc::channel();
        let started = Instant::now();
        let updates = spawn_with_test_source_and_budget(
            HierarchyCommand::new(HierarchySource::Command("fixture".to_string())),
            Arc::new(GatedHierarchy {
                entered,
                release: Mutex::new(released),
            }),
            budget,
            move |answers| {
                answers
                    .publish(ScanStage::Completed, rows.clone())
                    .expect("publish completion");
                details
                    .recv()
                    .expect("keep the scan open for the late answer");
            },
        );
        waiting
            .recv_timeout(Duration::from_millis(200))
            .expect("discovery starts");
        let early = updates.recv_timeout(deadline);
        let elapsed = started.elapsed();
        eprintln!("bounded first publication: {} ms", elapsed.as_millis());
        release
            .send(())
            .expect("release discovery before assertions");
        assert!(elapsed < deadline, "first publication took {elapsed:?}");
        assert_eq!(
            early.expect("safe rows publish inside the startup budget"),
            CensusUpdate::Local {
                rows:      Vec::new(),
                hierarchy: HierarchySnapshot::default(),
                stage:     ScanStage::Completed,
            }
        );
        let late = updates.recv_timeout(deadline);
        finish.send(()).expect("release details before assertions");
        assert_eq!(
            late.expect("failed discovery answers during detail reads"),
            noted(expected, HierarchyNotice::Failed(HierarchyError::TimedOut))
        );
    }
"#;

    const LOCAL_SOURCE: &str = r"#[test]
fn original() {
    let rows = collect();
    serve(move |answers| { publish(answers); });
    rows();
}
";
}
