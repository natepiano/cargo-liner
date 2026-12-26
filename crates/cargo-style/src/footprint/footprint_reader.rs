//! Find the committed files that need an edit for a finding.

#[cfg(test)]
use std::cell::Cell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::hash_map::Entry;
use std::path::Path;

use fancy_regex::Error;
use regex::Regex;
use serde::Serialize;

use super::checkout_crates::CheckoutCrates;
use super::checkout_crates::CrateRoot;
use super::constants::MODULE_SYNTAX_BYTES;
use super::constants::UNREAD_PATH_STRING;
use super::footprint_paths::FootprintPaths;
use super::name_search::NameSearch;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::NamingSearch;
use crate::finding_source::SearchFiles;
use crate::ledger_read::FindingEdit;
use crate::ledger_read::HeldRename;
use crate::module_scan;
use crate::module_scan::ModuleScanReading;
use crate::module_sites;
use crate::module_sites::CrateLibrary;
use crate::module_sites::FileModule;
use crate::module_sites::ModuleMove;
use crate::module_sites::ModuleSiteReading;
use crate::module_sites::ModuleSiteRefusal;
use crate::module_sites::ModuleSites;
use crate::rename_classifiers;
use crate::rename_classifiers::FileRename;
use crate::rename_classifiers::FindingChange;
use crate::rename_classifiers::RenameClassifiers;
use crate::request::NameWordClass;
use crate::retained_reads::RetainedReads;
use crate::source_sites;
use crate::tokenizer;
use crate::tokenizer::Token;
use crate::unicode_tables::SPACE;
use crate::unicode_tables::WORD;

/// The extra commit to search after the synced tip, if the caller supplied one.
pub(crate) enum FootprintBase {
    SyncedOnly,
    WithBase(String),
}

/// The paths to edit.
/// `uncertain` holds files with an unread `#[path]` attribute.
#[derive(Serialize)]
pub(crate) struct Footprint {
    files:     Vec<String>,
    uncertain: Vec<String>,
}

impl Footprint {
    pub(crate) fn files(&self) -> &[String] { &self.files }

    pub(crate) fn uncertain(&self) -> &[String] { &self.uncertain }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FootprintError {
    #[error(transparent)]
    Source(#[from] FindingSourceFailure),
    #[error("cannot classify the finding edit")]
    ClassifyFinding(#[source] Box<Error>),
    #[error("cannot match a module path")]
    MatchModulePath(#[source] regex::Error),
}

impl FootprintError {
    fn classify_finding(error: Error) -> Self { Self::ClassifyFinding(Box::new(error)) }
}

#[derive(Clone, Copy)]
enum UnreadPathString {
    Present,
    Absent,
}

impl From<bool> for UnreadPathString {
    fn from(present: bool) -> Self { if present { Self::Present } else { Self::Absent } }
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct NamedVersion {
    path: String,
    blob: String,
}

struct ModuleSyntax {
    text:   Vec<char>,
    tokens: Vec<Token>,
}

impl ModuleSyntax {
    fn read(source: &mut FindingSource<'_>, blob: &str) -> Result<Self, FootprintError> {
        let text: Vec<_> = source.text(blob)?.chars().collect();
        let tokens = tokenizer::read_with_comments(&text).tokens;
        #[cfg(test)]
        TOKEN_READS.set(TOKEN_READS.get() + 1);
        Ok(Self { text, tokens })
    }
}

/// The commits a footprint reads: the synced tip, then a base that differs from it.
struct FootprintCommits {
    synced_tip: String,
    base:       FootprintBase,
}

impl FootprintCommits {
    fn iter(&self) -> impl Iterator<Item = &String> {
        let base = match &self.base {
            FootprintBase::SyncedOnly => None,
            FootprintBase::WithBase(commit) => Some(commit),
        };
        std::iter::once(&self.synced_tip).chain(base)
    }

    /// The last commit the footprint reads: the base, or the synced tip without one.
    fn last(&self) -> &str {
        match &self.base {
            FootprintBase::SyncedOnly => &self.synced_tip,
            FootprintBase::WithBase(commit) => commit,
        }
    }
}

/// The source reads and checkout inputs shared by every footprint in one request.
pub(crate) struct FootprintReader<'a> {
    crates:       CheckoutCrates<'a>,
    commits:      FootprintCommits,
    classifiers:  RenameClassifiers,
    unread_path:  Regex,
    names:        HashMap<String, Vec<NamedVersion>>,
    qualified:    HashMap<String, Vec<String>>,
    unread_blobs: HashMap<String, UnreadPathString>,
    declarations: HashMap<String, ModuleScanReading>,
    syntax:       RetainedReads<String, ModuleSyntax>,
}

impl<'a> FootprintReader<'a> {
    pub(crate) fn new(
        checkout: &'a Path,
        synced_tip: String,
        base: FootprintBase,
    ) -> Result<Self, FootprintError> {
        let base = match base {
            FootprintBase::WithBase(commit) if commit == synced_tip => FootprintBase::SyncedOnly,
            base => base,
        };
        let commits = FootprintCommits { synced_tip, base };
        Ok(Self {
            crates: CheckoutCrates::new(checkout),
            commits,
            classifiers: RenameClassifiers::new().map_err(FootprintError::classify_finding)?,
            unread_path: unread_path_pattern().map_err(FootprintError::MatchModulePath)?,
            names: HashMap::new(),
            qualified: HashMap::new(),
            unread_blobs: HashMap::new(),
            declarations: HashMap::new(),
            syntax: RetainedReads::new(MODULE_SYNTAX_BYTES),
        })
    }

    /// Collect all ticket names before reading any commit. Keep the same word boundaries as Git.
    pub(crate) fn prepare_edits<'b>(
        &mut self,
        edits: impl Iterator<Item = (&'b str, &'b FindingEdit)>,
        source: &mut FindingSource<'_>,
    ) -> Result<(), FootprintError> {
        for (path, edit) in edits {
            match self
                .classifiers
                .classify(path, edit)
                .map_err(FootprintError::classify_finding)?
            {
                FindingChange::FileMoves(plan) => {
                    for moved in plan.moves() {
                        self.names
                            .entry(rename_classifiers::stem(&moved.old).to_owned())
                            .or_default();
                    }
                },
                FindingChange::QualifiedRename { old } => {
                    self.qualified.entry(old.to_owned()).or_default();
                },
                FindingChange::ModuleOwners => {
                    self.names
                        .entry(rename_classifiers::module_name(path).to_owned())
                        .or_default();
                },
                FindingChange::RecordedPaths => {},
            }
        }
        if !self.names.is_empty() {
            self.names.entry("path".to_owned()).or_default();
        }
        if self.names.is_empty() && self.qualified.is_empty() {
            return Ok(());
        }
        let names = self
            .names
            .keys()
            .map(|name| (name.clone(), SearchFiles::Rust))
            .chain(
                self.qualified
                    .keys()
                    .map(|name| (name.clone(), SearchFiles::RustAndMarkdown)),
            )
            .collect();
        let mut search = NameSearch::new(names, NameWordClass::Ascii)?;
        let rust_count = self.names.len();
        let mut seen = HashSet::new();
        let mut matched_paths = HashSet::new();
        for commit in self.commits.iter() {
            search.scan(source, commit, |index, name, path, blob| {
                if index < rust_count
                    && let Some(versions) = self.names.get_mut(name)
                    && seen.insert((index, path.to_owned(), blob.to_owned()))
                {
                    versions.push(NamedVersion {
                        path: path.to_owned(),
                        blob: blob.to_owned(),
                    });
                }
                if index >= rust_count
                    && let Some(paths) = self.qualified.get_mut(name)
                    && matched_paths.insert((index, path.to_owned()))
                {
                    paths.push(path.to_owned());
                }
            })?;
        }
        Ok(())
    }

    pub(crate) fn read(
        &mut self,
        finding: &HeldRename,
        source: &mut FindingSource<'_>,
    ) -> Result<Footprint, FootprintError> {
        self.edit_paths(&finding.anchor.path, &finding.edit, &finding.needs, source)
    }

    pub(crate) fn edit_paths(
        &mut self,
        path: &str,
        edit: &FindingEdit,
        needs: &[String],
        source: &mut FindingSource<'_>,
    ) -> Result<Footprint, FootprintError> {
        let mut files = FootprintPaths::default();
        let mut uncertain = FootprintPaths::default();
        files.add(path);
        match self
            .classifiers
            .classify(path, edit)
            .map_err(FootprintError::classify_finding)?
        {
            FindingChange::FileMoves(plan) => {
                for moved in plan.moves() {
                    files.add(&moved.old);
                    files.add(&moved.new);
                }
                for moved in plan.moves() {
                    self.add_move_sites(source, moved, &mut files, &mut uncertain)?;
                }
            },
            FindingChange::QualifiedRename { old } => {
                self.add_qualified_paths(source, old, &mut files)?;
            },
            FindingChange::ModuleOwners => {
                self.add_owners(source, path, &mut files)?;
                self.add_split_destinations(source, path, edit, &mut files)?;
            },
            FindingChange::RecordedPaths => {},
        }
        for need in needs {
            files.add(need);
        }
        Ok(Footprint {
            files:     files.paths,
            uncertain: uncertain.paths,
        })
    }

    fn add_split_destinations(
        &self,
        source: &mut FindingSource<'_>,
        path: &str,
        edit: &FindingEdit,
        files: &mut FootprintPaths,
    ) -> Result<(), FootprintError> {
        let base = self.commits.last();
        let mut existing = Vec::new();
        for path in self
            .classifiers
            .split_destinations(path, edit)
            .map_err(FootprintError::classify_finding)?
        {
            if source.blob(base, &path)?.is_some() {
                existing.push(path);
            } else {
                files.add(&path);
            }
        }
        for path in existing {
            files.add(&path);
        }
        Ok(())
    }

    fn add_move_sites(
        &mut self,
        source: &mut FindingSource<'_>,
        moved: &FileRename,
        files: &mut FootprintPaths,
        uncertain: &mut FootprintPaths,
    ) -> Result<(), FootprintError> {
        let root = self.crates.root_for(&moved.old);
        for named in self.declaring_versions(source, rename_classifiers::stem(&moved.old))? {
            let CrateRoot::Found { folder, library } = &root else {
                files.add(&named.path);
                continue;
            };
            let file_module = FileModule::for_path(&named.path, folder);
            if matches!(file_module, FileModule::Outside(_))
                && !outside_candidate(source.text(&named.blob)?, &moved.old, library)
                && matches!(
                    self.unread_path_string(source, &named.blob)?,
                    UnreadPathString::Absent
                )
            {
                continue;
            }
            let FileModule::Crate { mut path } = FileModule::for_path(&moved.old, folder) else {
                files.add(&named.path);
                continue;
            };
            path.pop();
            let query = ModuleMove::new(
                moved.old.clone(),
                moved.new.clone(),
                file_module,
                path,
                library.clone(),
            );
            let syntax = self.module_syntax(source, named.blob)?;
            for reading in
                module_sites::read_tokens(&syntax.text, &syntax.tokens, &named.path, &[query])
            {
                match reading {
                    ModuleSiteReading::Sites {
                        module_sites: ModuleSites::Absent,
                    } => {},
                    ModuleSiteReading::Refused(ModuleSiteRefusal::UncertainModulePath) => {
                        files.add(&named.path);
                        uncertain.add(&named.path);
                    },
                    _ => files.add(&named.path),
                }
            }
        }
        Ok(())
    }

    fn add_owners(
        &mut self,
        source: &mut FindingSource<'_>,
        path: &str,
        files: &mut FootprintPaths,
    ) -> Result<(), FootprintError> {
        let root = self.crates.root_for(path);
        for named in self.declaring_versions(source, rename_classifiers::module_name(path))? {
            if named.path == path {
                continue;
            }
            if let CrateRoot::Found { folder, .. } = &root
                && let FileModule::Crate { path: mut parent } = FileModule::for_path(path, folder)
            {
                parent.pop();
                let declarations = self.module_declarations(source, named.blob)?;
                if let ModuleScanReading::Value(reading) = declarations
                    && !reading.declares(
                        &named.path,
                        &FileModule::for_path(&named.path, folder),
                        &parent,
                        path,
                    )
                {
                    continue;
                }
            }
            files.add(&named.path);
        }
        Ok(())
    }

    fn declaring_versions(
        &mut self,
        source: &mut FindingSource<'_>,
        name: &str,
    ) -> Result<Vec<NamedVersion>, FootprintError> {
        let paths = self.named_versions(source, "path")?;
        let mut versions = self.named_versions(source, name)?;
        let mut seen: HashSet<_> = versions.iter().cloned().collect();
        for named in paths {
            if matches!(
                self.unread_path_string(source, &named.blob)?,
                UnreadPathString::Present
            ) && seen.insert(named.clone())
            {
                versions.push(named);
            }
        }
        Ok(versions)
    }

    fn add_qualified_paths(
        &mut self,
        source: &mut FindingSource<'_>,
        name: &str,
        files: &mut FootprintPaths,
    ) -> Result<(), FootprintError> {
        let paths = match self.qualified.entry(name.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let mut paths = FootprintPaths::default();
                for commit in self.commits.iter() {
                    let search = NamingSearch::Footprint(SearchFiles::RustAndMarkdown);
                    for path in source.paths_naming(commit, name, search)?.iter() {
                        paths.add(path);
                    }
                }
                entry.insert(paths.paths)
            },
        };
        for path in paths {
            files.add(path);
        }
        Ok(())
    }

    fn named_versions(
        &mut self,
        source: &mut FindingSource<'_>,
        name: &str,
    ) -> Result<Vec<NamedVersion>, FootprintError> {
        let versions = match self.names.entry(name.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let mut versions = Vec::new();
                let mut seen = HashSet::new();
                for commit in self.commits.iter() {
                    let search = NamingSearch::Footprint(SearchFiles::Rust);
                    for path in source.paths_naming(commit, name, search)?.iter() {
                        let blob = source.candidate_blob(commit, path)?;
                        let _ = source.text(&blob)?;
                        let named = NamedVersion {
                            path: path.clone(),
                            blob,
                        };
                        if seen.insert(named.clone()) {
                            versions.push(named);
                        }
                    }
                }
                entry.insert(versions)
            },
        };
        Ok(versions.clone())
    }

    fn unread_path_string(
        &mut self,
        source: &mut FindingSource<'_>,
        blob: &str,
    ) -> Result<UnreadPathString, FootprintError> {
        Ok(match self.unread_blobs.entry(blob.to_owned()) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => {
                let present = self.unread_path.is_match(source.text(blob)?);
                *entry.insert(present.into())
            },
        })
    }

    // Owners need only declarations. File moves also need the text and tokens.
    fn module_declarations(
        &mut self,
        source: &mut FindingSource<'_>,
        blob: String,
    ) -> Result<&ModuleScanReading, FootprintError> {
        Ok(match self.declarations.entry(blob) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let parsed;
                let syntax = if let Some(syntax) = self.syntax.get(entry.key()) {
                    syntax
                } else {
                    parsed = ModuleSyntax::read(source, entry.key())?;
                    &parsed
                };
                entry.insert(module_scan::read_tokens(&syntax.tokens))
            },
        })
    }

    fn module_syntax(
        &mut self,
        source: &mut FindingSource<'_>,
        blob: String,
    ) -> Result<&ModuleSyntax, FootprintError> {
        self.syntax.read(blob, |blob| {
            let syntax = ModuleSyntax::read(source, blob)?;
            let bytes = syntax.text.capacity() * size_of::<char>()
                + syntax.tokens.capacity() * size_of::<Token>()
                + syntax
                    .tokens
                    .iter()
                    .map(|token| token.value.capacity())
                    .sum::<usize>();
            Ok((syntax, bytes))
        })
    }
}

fn outside_candidate(text: &str, moved: &str, library: &CrateLibrary) -> bool {
    text.contains(rename_classifiers::filename(moved))
        || matches!(library, CrateLibrary::Named { name } if text.contains(name))
}

fn unread_path_pattern() -> Result<Regex, regex::Error> {
    // The search only needs existence. The pattern can consume the character before "path".
    Regex::new(
        &UNREAD_PATH_STRING
            .replace("{word}", &source_sites::class_ranges(WORD))
            .replace("{space}", &source_sites::class_ranges(SPACE)),
    )
}

#[cfg(test)]
thread_local! {
    static TOKEN_READS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;

    use cargo_berth_test_support::fixture_tempdir;

    use super::*;
    use crate::ledger_read::FindingKind;

    #[test]
    fn two_restructures_read_the_shared_owner_once() -> Result<(), Box<dyn Error>> {
        let folder = fixture_tempdir("cargo-style-owners-");
        let repo = gix::init(folder.path())?;
        fs::create_dir(folder.path().join("src"))?;
        let owner = b"mod first; mod second;";
        fs::write(folder.path().join("src/lib.rs"), owner)?;
        let blob = repo.write_blob(owner)?.to_string();
        let mut source = FindingSource::open(folder.path())?;
        let mut reader =
            FootprintReader::new(folder.path(), String::new(), FootprintBase::SyncedOnly)?;
        reader.names.insert("path".to_owned(), Vec::new());
        let edit = FindingEdit {
            kind:   FindingKind::Restructure,
            before: String::new(),
            after:  String::new(),
        };
        TOKEN_READS.set(0);
        for name in ["first", "second"] {
            reader.names.insert(
                name.to_owned(),
                vec![NamedVersion {
                    path: "src/lib.rs".to_owned(),
                    blob: blob.clone(),
                }],
            );
            let path = format!("src/{name}.rs");
            let footprint = reader.edit_paths(&path, &edit, &[], &mut source)?;
            assert_eq!(footprint.files(), [path, "src/lib.rs".to_owned()]);
        }
        assert_eq!(TOKEN_READS.get(), 1);
        Ok(())
    }

    #[test]
    fn unread_path_match_handles_repeated_comment_markers() -> Result<(), regex::Error> {
        let pattern = unread_path_pattern()?;
        let prefix = format!("path = // {}\n", "// ".repeat(256));
        assert!(!pattern.is_match(&format!(r#"{prefix}"plain""#)));
        assert!(pattern.is_match(&format!(r##"{prefix}r#"raw"#"##)));
        assert!(pattern.is_match(r#"path /* comment */ = "with\escape""#));
        assert!(!pattern.is_match(r##"other_path = r#"raw"#"##));
        Ok(())
    }

    #[test]
    fn unread_path_match_agrees_with_python() -> Result<(), regex::Error> {
        let pattern = unread_path_pattern()?;
        // Python 3.13 re.search supplied the expected results.
        let cases = [
            ("path\u{1c}= r#\"x\"#", true),
            ("\u{301}path = r#\"x\"#", true),
            (r##"²path = r#"x"#"##, false),
            (r##"πpath = r#"x"#"##, false),
            (r##"٣path = r#"x"#"##, false),
            (r##"Ⅷpath = r#"x"#"##, false),
            ("\u{203f}path = r#\"x\"#", true),
            ("path=\u{2003}r#\"x\"#", true),
            ("path\u{200b}= r#\"x\"#", false),
            ("\u{2ebf0}path = r#\"x\"#", false),
            (r##"path = r#"x"#"##, true),
            (r##"_path = r#"x"#"##, false),
            (r##"1path = r#"x"#"##, false),
            (r##"pathx = r#"x"#"##, false),
            (r#"path = "plain""#, false),
            (r#"path /* comment */ = "with\escape""#, true),
            ("path // comment\n= /* other\ncomment */ r\"x\"", true),
            (r##"path /* a */ b */ = r#"x"#"##, true),
            (r##"path // = r#"x"#"##, true),
        ];
        for (source, expected) in cases {
            assert_eq!(pattern.is_match(source), expected, "{source:?}");
        }
        Ok(())
    }
}
