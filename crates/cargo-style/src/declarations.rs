//! Read the declared items of a Rust file, with their word spans, owners and import scopes.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use serde::Serialize;
use serde::Serializer;

#[cfg(test)]
use crate::tokenizer;
use crate::tokenizer::Token;
use crate::word_syntax;

/// The direct owner of a declaration.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DeclarationOwner {
    Module,
    ImplOrTrait(String),
}

/// The import scope of a declaration or its owning impl header.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ImportPosition {
    FileLevel,
    BlockScoped(usize),
}

/// An impl has no target of this kind, or its target cannot be read.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ImplementationState {
    None,
    Unreadable,
}

/// A complete impl path and its generic arguments.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub(crate) struct ImplementedPath {
    pub(crate) path:      Vec<String>,
    pub(crate) arguments: Vec<String>,
    pub(crate) position:  ImportPosition,
}

/// The trait or type relationship of a direct impl member.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(untagged)]
pub(crate) enum ImplMembership {
    State(ImplementationState),
    Path(ImplementedPath),
}

impl ImplMembership {
    const fn none() -> Self { Self::State(ImplementationState::None) }

    const fn unreadable() -> Self { Self::State(ImplementationState::Unreadable) }

    const fn at(mut self, position: ImportPosition) -> Self {
        if let Self::Path(path) = &mut self {
            path.position = position;
        }
        self
    }
}

/// One named declaration and its source lines.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub(crate) struct DeclaredItem {
    keyword:           String,
    pub(crate) name:   String,
    owner:             DeclarationOwner,
    keyword_line:      usize,
    first_line:        usize,
    last_line:         usize,
    implemented_trait: ImplMembership,
    import_position:   ImportPosition,
    implemented_type:  ImplMembership,
}

impl DeclaredItem {
    pub(crate) const fn implemented_type(&self) -> &ImplMembership { &self.implemented_type }

    pub(crate) const fn import_position(&self) -> &ImportPosition { &self.import_position }

    pub(crate) const fn keyword(&self) -> &str { self.keyword.as_str() }

    pub(crate) const fn keyword_line(&self) -> usize { self.keyword_line }

    pub(crate) const fn owner(&self) -> &DeclarationOwner { &self.owner }

    pub(crate) const fn is_module_item(&self) -> bool {
        matches!(self.owner, DeclarationOwner::Module)
    }

    pub(crate) const fn implemented_trait(&self) -> &ImplMembership { &self.implemented_trait }

    pub(crate) fn same_declaration(&self, other: &Self) -> bool {
        self.keyword == other.keyword && self.name == other.name && self.owner == other.owner
    }

    pub(crate) fn same_readable_membership(&self, other: &Self) -> bool {
        !matches!(
            self.implemented_type,
            ImplMembership::State(ImplementationState::Unreadable)
        ) && !matches!(
            self.implemented_trait,
            ImplMembership::State(ImplementationState::Unreadable)
        ) && self.implemented_type == other.implemented_type
            && self.implemented_trait == other.implemented_trait
    }

    pub(crate) fn has_proved_body(&self) -> bool {
        matches!(
            self.keyword.as_str(),
            "fn" | "struct" | "enum" | "union" | "type" | "trait"
        )
    }

    pub(crate) const fn lines(&self) -> RangeInclusive<usize> { self.first_line..=self.last_line }
}

/// The word indexes of a complete or incomplete braced body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct BodyWords {
    pub(crate) open:  usize,
    pub(crate) close: usize,
}

/// A declaration ends at a semicolon or has a braced body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ItemBody {
    NoBody,
    Braced(BodyWords),
}

impl Serialize for ItemBody {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::NoBody => serializer.serialize_str("none"),
            Self::Braced(body) => body.serialize(serializer),
        }
    }
}

/// The keyword, end, and body word indexes of one item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ItemSpan {
    keyword:         usize,
    end:             usize,
    pub(crate) body: ItemBody,
}

impl ItemSpan {
    pub(crate) const fn keyword_word(&self) -> usize { self.keyword }
}

/// A file's declarations and their token indexes.
#[derive(Debug, Serialize)]
pub(crate) struct DeclaredFile {
    pub(crate) items: Vec<DeclaredItem>,
    pub(crate) spans: Vec<ItemSpan>,
    others:           Vec<ItemSpan>,
}

pub(crate) enum DeclarationAt<'a> {
    Named(&'a DeclaredItem),
    Unnamed,
}

/// The index of the declaration that owns a line in this file.
pub(crate) enum DeclarationIndexAt {
    Named(usize),
    Unnamed,
}

impl DeclaredFile {
    pub(crate) const fn span_storage_bytes(&self) -> usize {
        (self.spans.capacity() + self.others.capacity()) * size_of::<ItemSpan>()
    }

    pub(crate) fn at(&self, word_lines: &[usize], line: usize) -> DeclarationAt<'_> {
        match self.index_at(word_lines, line) {
            DeclarationIndexAt::Named(index) => DeclarationAt::Named(&self.items[index]),
            DeclarationIndexAt::Unnamed => DeclarationAt::Unnamed,
        }
    }

    pub(crate) fn index_at(&self, word_lines: &[usize], line: usize) -> DeclarationIndexAt {
        let Some(&target) = word_lines.get(word_lines.partition_point(|&word| word < line)) else {
            return DeclarationIndexAt::Unnamed;
        };
        let readable = self
            .items
            .iter()
            .zip(&self.spans)
            .enumerate()
            .filter(|(_, (item, _))| item.lines().contains(&target))
            .map(|(index, (item, span))| {
                (
                    (item.first_line, Reverse(item.last_line), span.keyword),
                    DeclarationIndexAt::Named(index),
                )
            });
        let others = self.others.iter().filter_map(|span| {
            let first = word_lines[span.keyword];
            let last = word_lines[span.end];
            (first..=last).contains(&target).then_some((
                (first, Reverse(last), span.keyword),
                DeclarationIndexAt::Unnamed,
            ))
        });
        readable
            .chain(others)
            .max_by_key(|(key, _)| *key)
            .map_or(DeclarationIndexAt::Unnamed, |(_, index)| index)
    }

    pub(crate) fn unique(&self, item: &DeclaredItem) -> bool {
        self.items
            .iter()
            .filter(|candidate| candidate.same_declaration(item))
            .take(2)
            .count()
            == 1
    }
}

/// A readable impl owner, or an owner whose members the reader omits.
#[derive(Clone, Debug)]
enum ImplOwner {
    Readable(String),
    Unreadable,
}

struct ImplHeader {
    owner:             ImplOwner,
    implemented_trait: ImplMembership,
    implemented_type:  ImplMembership,
}

struct OwningBody {
    body:   BodyWords,
    header: ImplHeader,
}

/// The path before generic arguments or a where clause.
pub(crate) fn type_path(words: &[String]) -> Vec<&str> {
    let finish = words
        .iter()
        .position(|value| matches!(value.as_str(), "<" | "where"))
        .unwrap_or(words.len());
    let path = &words[..finish];
    if path.len() % 2 != 1
        || !path
            .iter()
            .enumerate()
            .all(|(index, value)| match index % 2 {
                0 => word_syntax::identifier(value),
                _ => value == "::",
            })
    {
        return Vec::new();
    }
    path.iter().step_by(2).map(String::as_str).collect()
}

/// Read a full trait or type path without dropping trailing words.
fn implemented_path(words: &[String]) -> ImplMembership {
    let path = type_path(words);
    if path.is_empty() {
        return ImplMembership::unreadable();
    }
    let start = path.len() * 2 - 1;
    let readable = |arguments| {
        ImplMembership::Path(ImplementedPath {
            path: path.iter().map(|name| (*name).to_owned()).collect(),
            arguments,
            position: ImportPosition::FileLevel,
        })
    };
    if start == words.len() {
        return readable(Vec::new());
    }
    if word_syntax::word(words, start) != "<" || words.last().is_none_or(|value| value != ">") {
        return ImplMembership::unreadable();
    }
    let mut depth = 0_i64;
    let mut brackets = Vec::new();
    for (index, value) in words.iter().enumerate().skip(start) {
        match value.as_str() {
            "(" | "[" | "{" => brackets.push(value.as_str()),
            ")" | "]" | "}" => {
                let opening = match value.as_str() {
                    ")" => "(",
                    "]" => "[",
                    _ => "{",
                };
                if brackets.pop() != Some(opening) {
                    return ImplMembership::unreadable();
                }
            },
            _ if brackets.is_empty() => {
                depth += i64::from(value == "<") - i64::from(value == ">");
                if depth <= 0 && index != words.len() - 1 {
                    return ImplMembership::unreadable();
                }
            },
            _ => {},
        }
    }
    if depth != 0 || !brackets.is_empty() || words.len() - start <= 2 {
        return ImplMembership::unreadable();
    }
    readable(words[start..].to_vec())
}

/// Read an item through its closing brace or semicolon.
fn span(words: &[String], keyword: usize) -> ItemSpan {
    let braced = matches!(
        word_syntax::word(words, keyword),
        "fn" | "struct" | "enum" | "union" | "trait" | "mod" | "impl"
    );
    let mut cursor = keyword + 1;
    let mut generic_depth = 0_usize;
    while cursor < words.len() {
        match word_syntax::word(words, cursor) {
            "(" | "[" => cursor = word_syntax::closing(words, cursor),
            "<" => generic_depth += 1,
            ">" if generic_depth > 0 => generic_depth -= 1,
            "{" => {
                let end = word_syntax::closing(words, cursor);
                if braced && generic_depth == 0 {
                    return ItemSpan {
                        keyword,
                        end: end.min(words.len() - 1),
                        body: ItemBody::Braced(BodyWords {
                            open:  cursor,
                            close: end,
                        }),
                    };
                }
                cursor = end;
            },
            ";" => {
                return ItemSpan {
                    keyword,
                    end: cursor,
                    body: ItemBody::NoBody,
                };
            },
            _ => {},
        }
        cursor += 1;
    }
    ItemSpan {
        keyword,
        end: words.len() - 1,
        body: ItemBody::NoBody,
    }
}

/// Read the type after `for`, excluding higher-ranked bound separators.
fn impl_header(words: &[String], span: &ItemSpan) -> ImplHeader {
    let end = match &span.body {
        ItemBody::Braced(body) => body.open,
        ItemBody::NoBody => span.end,
    };
    let header = words.get(span.keyword + 1..end).unwrap_or_default();
    let mut depth = 0_i64;
    let mut begin = 0;
    if word_syntax::word(header, 0) == "<" {
        for (index, value) in header.iter().enumerate() {
            depth += i64::from(value == "<") - i64::from(value == ">");
            if depth == 0 {
                begin = index + 1;
                break;
            }
        }
    }
    depth = 0;
    let separator = (begin..header.len()).find(|&index| {
        depth += i64::from(header[index] == "<") - i64::from(header[index] == ">");
        header[index] == "for" && depth == 0 && word_syntax::word(header, index + 1) != "<"
    });
    let type_start = separator.map_or(begin, |index| index + 1);
    let type_words = &header[type_start..];
    let path = type_path(type_words);
    depth = 0;
    let type_end = type_words
        .iter()
        .position(|value| {
            depth += i64::from(value == "<") - i64::from(value == ">");
            value == "where" && depth == 0
        })
        .unwrap_or(type_words.len());
    let implemented_type = implemented_path(&type_words[..type_end]);
    let implemented_trait = separator.map_or_else(ImplMembership::none, |index| {
        implemented_path(&header[begin..index])
    });
    ImplHeader {
        owner: path.last().map_or(ImplOwner::Unreadable, |name| {
            ImplOwner::Readable((*name).to_owned())
        }),
        implemented_trait,
        implemented_type,
    }
}

/// Read each item keyword and its span in source order.
fn item_spans(words: &[String]) -> BTreeMap<usize, ItemSpan> {
    let starts = word_syntax::item_starts(words);
    words
        .iter()
        .enumerate()
        .filter(|(index, value)| {
            starts.contains(index)
                && matches!(
                    value.as_str(),
                    "fn" | "struct"
                        | "enum"
                        | "union"
                        | "trait"
                        | "type"
                        | "const"
                        | "static"
                        | "mod"
                        | "impl"
                        | "use"
                )
        })
        .map(|(index, _)| (index, span(words, index)))
        .collect()
}

/// Record the nearest brace block for every item header.
fn enclosing_braces(
    words: &[String],
    all_spans: &BTreeMap<usize, ItemSpan>,
) -> BTreeMap<usize, usize> {
    let mut enclosing = BTreeMap::new();
    let mut braces = Vec::new();
    for (index, value) in words.iter().enumerate() {
        if all_spans.contains_key(&index)
            && let Some(&parent) = braces.last()
        {
            enclosing.insert(index, parent);
        }
        match value.as_str() {
            "{" => braces.push(index),
            "}" if !braces.is_empty() => {
                braces.pop();
            },
            _ => {},
        }
    }
    enclosing
}

/// Read the impl and trait bodies that directly own declarations.
fn owning_bodies(
    words: &[String],
    all_spans: &BTreeMap<usize, ItemSpan>,
    enclosing: &BTreeMap<usize, usize>,
) -> Vec<OwningBody> {
    let mut owning = Vec::new();
    for (&index, span) in all_spans {
        if let ItemBody::Braced(body) = &span.body {
            match word_syntax::word(words, index) {
                "impl" => {
                    let mut header = impl_header(words, span);
                    if enclosing.contains_key(&index) {
                        header.implemented_trait = header
                            .implemented_trait
                            .at(ImportPosition::BlockScoped(index));
                        header.implemented_type = header
                            .implemented_type
                            .at(ImportPosition::BlockScoped(index));
                    }
                    owning.push(OwningBody {
                        body: body.clone(),
                        header,
                    });
                },
                "trait" if index + 1 < words.len() => owning.push(OwningBody {
                    body:   body.clone(),
                    header: ImplHeader {
                        owner:             ImplOwner::Readable(words[index + 1].clone()),
                        implemented_trait: ImplMembership::none(),
                        implemented_type:  ImplMembership::none(),
                    },
                }),
                _ => {},
            }
        }
    }
    owning
}

/// Read declarations from a request's shared token reading.
pub(crate) fn read_tokens(tokens: &[Token]) -> DeclaredFile {
    let words: Vec<String> = tokens.iter().map(|token| token.value.clone()).collect();
    let mut first_attribute = BTreeMap::new();
    for (start, keyword) in word_syntax::attribute_owners(&words).into_iter().rev() {
        first_attribute.insert(keyword, start);
    }
    let all_spans = item_spans(&words);
    let body_headers: BTreeMap<usize, usize> = all_spans
        .iter()
        .filter_map(|(&index, span)| match &span.body {
            ItemBody::Braced(body) => Some((body.open, index)),
            ItemBody::NoBody => None,
        })
        .collect();
    let enclosing = enclosing_braces(&words, &all_spans);
    let owning = owning_bodies(&words, &all_spans, &enclosing);
    let mut file = DeclaredFile {
        items:  Vec::new(),
        spans:  Vec::new(),
        others: Vec::new(),
    };
    for (index, span) in all_spans {
        let keyword = word_syntax::word(&words, index);
        if matches!(keyword, "impl" | "use") {
            file.others.push(span);
            continue;
        }
        let offset = match (keyword, word_syntax::word(&words, index + 1)) {
            ("static", "mut") => 2,
            _ => 1,
        };
        let name = word_syntax::word(&words, index + offset);
        if matches!(name, "" | "_" | "fn") || !word_syntax::identifier(name) {
            continue;
        }
        let owning_header = owning
            .iter()
            .find(|body| Some(&body.body.open) == enclosing.get(&index));
        let (owner, implemented_trait, implemented_type) =
            match owning_header.map(|body| &body.header) {
                Some(ImplHeader {
                    owner: ImplOwner::Unreadable,
                    ..
                }) => continue,
                Some(ImplHeader {
                    owner: ImplOwner::Readable(name),
                    implemented_trait,
                    implemented_type,
                }) => (
                    DeclarationOwner::ImplOrTrait(name.clone()),
                    implemented_trait.clone(),
                    implemented_type.clone(),
                ),
                None => (
                    DeclarationOwner::Module,
                    ImplMembership::none(),
                    ImplMembership::none(),
                ),
            };
        let import_header = match owner {
            DeclarationOwner::ImplOrTrait(_) => body_headers[&enclosing[&index]],
            DeclarationOwner::Module => index,
        };
        let import_position = if enclosing.contains_key(&import_header) {
            ImportPosition::BlockScoped(import_header)
        } else {
            ImportPosition::FileLevel
        };
        file.items.push(DeclaredItem {
            keyword: keyword.to_owned(),
            name: name.to_owned(),
            owner,
            keyword_line: tokens[index].line,
            first_line: tokens[*first_attribute.get(&index).unwrap_or(&index)].line,
            last_line: tokens[span.end].line,
            implemented_trait,
            import_position,
            implemented_type,
        });
        file.spans.push(span);
    }
    file
}

/// Read declarations for the tests without a request token reading.
#[cfg(test)]
pub(crate) fn read(text: &[char]) -> DeclaredFile { read_tokens(&tokenizer::tokenize(text)) }

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::DeclarationAt;
    use super::DeclarationOwner;
    use super::DeclaredFile;
    use super::DeclaredItem;
    use super::ImplMembership;
    use super::ImportPosition;
    use super::ItemSpan;
    use super::read;
    use super::read_tokens;
    use crate::tokenizer;

    /// A source text and every item that the reader declares for it, in source order.
    struct SourceItems {
        source: &'static str,
        items:  Vec<DeclaredItem>,
    }

    /// A file-level module item whose keyword, first and last lines are the same.
    fn module_item(keyword: &str, name: &str, line: usize) -> DeclaredItem {
        DeclaredItem {
            keyword:           keyword.to_owned(),
            name:              name.to_owned(),
            owner:             DeclarationOwner::Module,
            keyword_line:      line,
            first_line:        line,
            last_line:         line,
            implemented_trait: ImplMembership::none(),
            import_position:   ImportPosition::FileLevel,
            implemented_type:  ImplMembership::none(),
        }
    }

    fn named<'a>(file: &'a DeclaredFile, name: &str) -> Result<&'a DeclaredItem, String> {
        file.items
            .iter()
            .find(|item| item.name == name)
            .ok_or_else(|| format!("missing declaration for {name}"))
    }

    #[test]
    fn declaration_coordinates_include_attributes_and_skip_unnamed_headers() {
        let source = "use std::fmt;

/// The parent.
#[derive(Debug)]
pub struct Parent {
    old: u32,
}

impl fmt::Display for App {
    fn fmt(&self) -> u32 {
        1
    }
}
";
        let tokens = tokenizer::tokenize(&source.chars().collect::<Vec<_>>());
        let lines = tokens.iter().map(|token| token.line).collect::<Vec<_>>();
        let file = read_tokens(&tokens);
        for line in [6, 4, 3] {
            let declaration = file.at(&lines, line);
            assert!(matches!(
                declaration,
                DeclarationAt::Named(item)
                    if item.keyword == "struct" && item.name == "Parent" && item.is_module_item()
            ));
        }
        for line in [1, 9] {
            assert!(matches!(file.at(&lines, line), DeclarationAt::Unnamed));
        }
    }

    #[test]
    fn inline_and_top_level_structs_share_declaration_identity() -> Result<(), Box<dyn Error>> {
        let inline = read(&"mod a {\n    struct X;\n}\n".chars().collect::<Vec<_>>());
        let top = read(&"struct X;\n".chars().collect::<Vec<_>>());
        assert!(named(&inline, "X")?.same_declaration(named(&top, "X")?));
        Ok(())
    }

    #[test]
    fn trait_headers_preserve_the_method_owner() -> Result<(), Box<dyn Error>> {
        for header in [
            "impl Trait for Type",
            "impl<T> crate::traits::Trait<T> for Type<T>",
            "impl<T> Trait for Type<T> where T: for<'a> Fn(&'a str)",
            "impl<T: for<'a> Fn(&'a str)> Trait for Type<T>",
            "impl <Type as Family>::Trait for Type",
        ] {
            let source = format!("{header} {{\n    fn method(&self) {{}}\n}}\n");
            let tokens = tokenizer::tokenize(&source.chars().collect::<Vec<_>>());
            let lines = tokens.iter().map(|token| token.line).collect::<Vec<_>>();
            let file = read_tokens(&tokens);
            let DeclarationAt::Named(method) = file.at(&lines, 2) else {
                return Err(format!("missing method in {header}").into());
            };
            assert_eq!(method.keyword, "fn");
            assert_eq!(method.name, "method");
            assert_eq!(
                method.owner,
                DeclarationOwner::ImplOrTrait("Type".to_owned())
            );
            if header.contains("as Family") {
                assert_eq!(method.implemented_trait, ImplMembership::unreadable());
                continue;
            }
            let ImplMembership::Path(path) = &method.implemented_trait else {
                return Err(format!("missing trait in {header}").into());
            };
            assert_eq!(path.position, ImportPosition::FileLevel, "{header}");
            if header.contains("crate::") {
                assert_eq!(path.path, ["crate", "traits", "Trait"]);
                assert_eq!(path.arguments, ["<", "T", ">"]);
            } else {
                assert_eq!(path.path, ["Trait"]);
                assert_eq!(path.arguments, Vec::<String>::new());
            }
        }
        Ok(())
    }

    #[test]
    fn trait_arguments_ignore_spaces_but_distinguish_types() -> Result<(), Box<dyn Error>> {
        let membership = |argument: &str| {
            let source = format!("impl Trait{argument} for Type {{ fn method() {{}} }}");
            let file = read(&source.chars().collect::<Vec<_>>());
            named(&file, "method").map(|item| item.implemented_trait.clone())
        };
        let first = membership("<u8>")?;
        assert_ne!(first, membership("<u16>")?);
        assert_eq!(first, membership(" < u8 >")?);
        Ok(())
    }

    #[test]
    fn only_direct_impl_members_inherit_the_trait() -> Result<(), Box<dyn Error>> {
        let source = "impl Type {
    fn inherent() {}
}
trait Trait {
    fn required();
}
impl Trait for Type {
    fn method() {
        fn nested() {}
        { fn block_nested() {} }
    }
    const VALUE: u32 = {
        fn constant_nested() {}
        1
    };
}
";
        let file = read(&source.chars().collect::<Vec<_>>());
        for (name, owner) in [
            ("inherent", DeclarationOwner::ImplOrTrait("Type".to_owned())),
            (
                "required",
                DeclarationOwner::ImplOrTrait("Trait".to_owned()),
            ),
            ("nested", DeclarationOwner::Module),
            ("block_nested", DeclarationOwner::Module),
            ("constant_nested", DeclarationOwner::Module),
        ] {
            let item = named(&file, name)?;
            assert_eq!(item.owner, owner, "{name}");
            assert_eq!(item.implemented_trait, ImplMembership::none(), "{name}");
        }
        let ImplMembership::Path(path) = &named(&file, "method")?.implemented_trait else {
            return Err("missing trait membership".into());
        };
        assert_eq!(path.path, ["Trait"]);
        assert_eq!(path.arguments, Vec::<String>::new());
        assert_eq!(path.position, ImportPosition::FileLevel);
        Ok(())
    }

    #[test]
    fn implementing_types_keep_paths_arguments_and_scope() -> Result<(), Box<dyn Error>> {
        let source = "impl<T> Trait for one::Type<T> where T: Copy {
    fn first() {}
}
fn enclosing() {
    impl Trait for two::Type<u8> {
        fn second() {}
    }
}
impl Type {
    fn inherent() {}
}
";
        let file = read(&source.chars().collect::<Vec<_>>());
        let first = named(&file, "first")?;
        let second = named(&file, "second")?;
        assert_eq!(first.owner, second.owner);
        for (item, module, argument) in [(first, "one", "T"), (second, "two", "u8")] {
            let ImplMembership::Path(path) = item.implemented_type() else {
                return Err(format!("missing type for {}", item.name).into());
            };
            assert_eq!(path.path, [module, "Type"]);
            assert_eq!(path.arguments, ["<", argument, ">"]);
            if module == "one" {
                assert_eq!(path.position, ImportPosition::FileLevel);
            } else {
                assert!(matches!(path.position, ImportPosition::BlockScoped(_)));
            }
        }
        let ImplMembership::Path(path) = named(&file, "inherent")?.implemented_type() else {
            return Err("missing inherent type".into());
        };
        assert_eq!(path.path, ["Type"]);
        assert_eq!(path.arguments, Vec::<String>::new());
        assert_eq!(path.position, ImportPosition::FileLevel);
        assert_eq!(
            named(&file, "enclosing")?.implemented_type,
            ImplMembership::none()
        );
        Ok(())
    }

    #[test]
    fn span_storage_counts_unused_capacity_in_both_vectors() {
        let file = DeclaredFile {
            items:  Vec::new(),
            spans:  Vec::with_capacity(3),
            others: Vec::with_capacity(7),
        };
        let named_bytes = file.spans.capacity() * size_of::<ItemSpan>();
        let unnamed_bytes = file.others.capacity() * size_of::<ItemSpan>();
        assert_eq!(file.span_storage_bytes(), named_bytes + unnamed_bytes);
    }

    #[test]
    fn members_keep_their_owner_paths_and_import_scope() -> Result<(), Box<dyn Error>> {
        let source = "fn other() { use other::Trait; }
fn host() { impl<T> path::Trait<T> for path::Value<T> where T: Copy { fn work() {} } }";
        let file = read(&source.chars().collect::<Vec<_>>());
        // The position is the token index of the impl keyword. The line of `other` has tokens 0 to
        // 10, and `fn host() {` has tokens 11 to 15.
        let position = ImportPosition::BlockScoped(16);
        let item = file
            .items
            .iter()
            .find(|item| item.name == "work")
            .ok_or("the method is missing")?;
        assert_eq!(
            item.owner,
            DeclarationOwner::ImplOrTrait("Value".to_owned())
        );
        assert_eq!(item.import_position, position);
        match &item.implemented_trait {
            ImplMembership::Path(path) => {
                assert_eq!(path.path, ["path", "Trait"]);
                assert_eq!(path.arguments, ["<", "T", ">"]);
                assert_eq!(path.position, position);
            },
            ImplMembership::State(_) => return Err("the trait path is unreadable".into()),
        }
        Ok(())
    }

    #[test]
    fn comments_and_line_endings_keep_item_lines() {
        for SourceItems { source, items } in [
            SourceItems {
                source: "//! docs naïve 😀\nmod child;\nfn work() { work(); }\n",
                items:  vec![module_item("mod", "child", 2), module_item("fn", "work", 3)],
            },
            SourceItems {
                source: "fn host() { let n = 1; }\n",
                items:  vec![module_item("fn", "host", 1)],
            },
            SourceItems {
                source: "fn work() {\r\n    work();\r\n}\r\n",
                items:  vec![DeclaredItem {
                    last_line: 3,
                    ..module_item("fn", "work", 1)
                }],
            },
            SourceItems {
                source: "fn work() { // comment\rwork(); }\n",
                items:  vec![module_item("fn", "work", 1)],
            },
            SourceItems {
                source: "fn host() { /* unfinished",
                items:  vec![module_item("fn", "host", 1)],
            },
        ] {
            let file = read(&source.chars().collect::<Vec<_>>());
            assert_eq!(file.items, items, "{source:?}");
        }
    }

    #[test]
    fn inline_module_items_keep_their_block_positions() {
        let source = "mod left { mod shared; } mod right { mod shared; }
mod nested { #[path = \"other.rs\"] mod r#type; }
#[cfg_attr(test, path = \"unknown.rs\")] mod conditional;
";
        let file = read(&source.chars().collect::<Vec<_>>());
        // Each position is the token index of the inner `mod` keyword. Line 1 has tokens 0 to 13,
        // and `mod nested { #[path = "other.rs"]` has tokens 14 to 22.
        let scoped = |name, line, index| DeclaredItem {
            import_position: ImportPosition::BlockScoped(index),
            ..module_item("mod", name, line)
        };
        assert_eq!(
            file.items,
            [
                module_item("mod", "left", 1),
                scoped("shared", 1, 3),
                module_item("mod", "right", 1),
                scoped("shared", 1, 10),
                module_item("mod", "nested", 2),
                scoped("r#type", 2, 23),
                module_item("mod", "conditional", 3),
            ]
        );
    }

    #[test]
    fn a_byte_that_is_not_utf8_declares_no_items() {
        let text = String::from_utf8_lossy(b"\xff");
        let file = read(&text.chars().collect::<Vec<_>>());
        assert!(file.items.is_empty(), "{:?}", file.items);
    }

    #[test]
    fn items_start_at_attributes_and_omit_unnamed_constants_and_unreadable_impl_owners() {
        let source = "#[inline]\nconst fn work() {} static mut STATE: u8 = 1; const _: u8 = 2; impl &Value { fn omitted() {} }";
        let file = read(&source.chars().collect::<Vec<_>>());
        assert_eq!(
            file.items
                .iter()
                .map(|item| (item.keyword.as_str(), item.name.as_str()))
                .collect::<Vec<_>>(),
            [("fn", "work"), ("static", "STATE")]
        );
        assert_eq!(file.items[0].first_line, 1);
        assert_eq!(file.items[0].keyword_line, 2);
    }
}
