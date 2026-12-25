use std::cell::OnceCell;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use syn::File;
use syn::parse_file;

use super::IdentifierCharacter;
use super::IncludedText;
use super::SourcePathKey;
use super::identifier_character;
use super::module_map::ModuleMap;
use super::source_path_key::SourcePathKeys;
use crate::compiler::SOURCE_DIR_SRC;
use crate::selection::Selection;

#[cfg(test)]
thread_local! {
    static SOURCE_READ_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One source file's text, parsed on the first request for its syntax.
pub(crate) struct ParsedSource {
    text:   String,
    syntax: OnceCell<syn::Result<File>>,
    words:  OnceCell<FxHashSet<String>>,
}

impl ParsedSource {
    pub(crate) fn text(&self) -> &str { &self.text }

    /// The file's syntax tree, or the error that kept it from parsing. The
    /// result is kept, so a second call does not parse again.
    pub(crate) fn syntax(&self) -> syn::Result<&File> {
        self.syntax
            .get_or_init(|| parse_file(&self.text))
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Whether the text has `word`, also in a comment or a literal. The word set is kept,
    /// so a second call does not read the text again. A raw name has its word without `r#`.
    pub(super) fn has_word(&self, word: &str) -> bool {
        self.words
            .get_or_init(|| {
                self.text
                    .split(|character| {
                        identifier_character(character) == IdentifierCharacter::NonMember
                    })
                    .map(str::to_string)
                    .collect()
            })
            .contains(word)
    }
}

impl From<String> for ParsedSource {
    fn from(text: String) -> Self {
        Self {
            text,
            syntax: OnceCell::new(),
            words: OnceCell::new(),
        }
    }
}

/// The source files and module maps one check reads, each read and parsed at
/// most once. `SourcePathKey` gives module walks and directory walks the same identity.
///
/// No entry is ever invalidated, so a cache must not outlive a write to the
/// tree. That holds by its lifetime: the runner builds one per
/// `build_selection`, after `cargo fix` may have rewritten files during the
/// check, and every fixer reads through it before any fix is written. The
/// validation check after a write builds a fresh one.
///
/// `Rc` and `RefCell` rather than `Arc` and `Mutex`: `proc_macro2` types are
/// `!Send`, so a syntax tree never leaves the thread that parsed it.
#[derive(Default)]
pub(crate) struct ParsedSources {
    pub(super) path_keys: Rc<SourcePathKeys>,
    sources:              RefCell<FxHashMap<SourcePathKey, Rc<ParsedSource>>>,
    module_maps:          RefCell<FxHashMap<SourcePathKey, Rc<ModuleMap>>>,
    /// The files that `IncludedText::files` gives for the declared files. All packages share this
    /// set, because one package can include a file of another package.
    included:             RefCell<FxHashSet<SourcePathKey>>,
    /// The manifest directory of each package that compiles a file. `env!("CARGO_MANIFEST_DIR")`
    /// in the file has these values.
    manifest_directories: RefCell<FxHashMap<SourcePathKey, BTreeSet<PathBuf>>>,
}

impl From<&BTreeMap<PathBuf, String>> for ParsedSources {
    /// Read proposed source text before a batch writes any file.
    fn from(files: &BTreeMap<PathBuf, String>) -> Self {
        let sources = Self::default();
        for (path, text) in files {
            sources.sources.borrow_mut().insert(
                sources.path_key(path),
                Rc::new(ParsedSource::from(text.clone())),
            );
        }
        sources
    }
}

impl ParsedSources {
    #[cfg(test)]
    pub(crate) fn source_read_attempts() -> usize { SOURCE_READ_ATTEMPTS.get() }

    /// Reuse the identity of a file or root throughout this source snapshot.
    pub(crate) fn path_key(&self, path: &Path) -> SourcePathKey { self.path_keys.key(path) }

    /// Compare physical identities before rendering a relative diagnostic path.
    pub(crate) fn display_path(&self, root: &Path, file: &Path) -> String {
        let root = self.path_key(root);
        let file = self.path_key(file);
        file.as_path()
            .strip_prefix(root.as_path())
            .unwrap_or(file.as_path())
            .to_string_lossy()
            .replace('\\', "/")
    }

    /// Seed module maps from Cargo's target roots, including integration tests
    /// and targets whose manifest paths do not follow the directory defaults.
    pub(crate) fn for_selection(selection: &Selection) -> Self {
        let parsed_sources = Self::default();
        for package_metadata in &selection.packages {
            let source_root = parsed_sources.path_key(&package_metadata.root.join(SOURCE_DIR_SRC));
            let crate_roots = package_metadata
                .targets
                .iter()
                .map(|target_metadata| target_metadata.src_path.clone())
                .collect::<Vec<_>>();
            let map = ModuleMap::for_package(&package_metadata.root, &crate_roots, &parsed_sources);
            parsed_sources
                .module_maps
                .borrow_mut()
                .insert(source_root, Rc::new(map));
        }
        parsed_sources
    }

    /// Read proposed source text that keeps the manifest directories of `self`. The edits of
    /// a batch do not change which packages compile a file.
    pub(crate) fn with_proposed_text(&self, files: &BTreeMap<PathBuf, String>) -> Self {
        Self {
            manifest_directories: self.manifest_directories.clone(),
            ..Self::from(files)
        }
    }

    pub(super) fn record_manifest_directories(&self, file: &Path, directories: &BTreeSet<PathBuf>) {
        self.manifest_directories
            .borrow_mut()
            .entry(self.path_key(file))
            .or_default()
            .extend(directories.iter().cloned());
    }

    /// The recorded manifest directories for `file`. The set is empty when no resolved
    /// `ModuleMap` declares `file`.
    pub(super) fn manifest_directories(&self, file: &Path) -> BTreeSet<PathBuf> {
        self.manifest_directories
            .borrow()
            .get(&self.path_key(file))
            .cloned()
            .unwrap_or_default()
    }

    pub(super) fn record_included(&self, path: &Path) {
        self.included.borrow_mut().insert(self.path_key(path));
    }

    /// Whether a file in a resolved `ModuleMap` includes `path` with `include!`.
    ///
    /// The text of an included file has the scope of each file that includes it. The
    /// syntax of `path` alone does not show which names that scope already has, so no
    /// import finding or new `use` line is safe there.
    pub(crate) fn is_included(&self, path: &Path) -> bool {
        self.included.borrow().contains(&self.path_key(path))
    }

    /// The text that `include!` adds to `file`. A fix in `file` must not add,
    /// remove or rename a binding whose name this text has.
    pub(crate) fn included_text(&self, file: &Path) -> IncludedText {
        IncludedText::for_file(file, self)
    }

    /// Keep all declared paths for files that resolve through a symlink.
    pub(super) fn declared_source_aliases(&self) -> BTreeMap<SourcePathKey, BTreeSet<PathBuf>> {
        let mut paths = BTreeMap::<_, BTreeSet<_>>::new();
        for map in self.module_maps.borrow().values() {
            for (path, _) in map.declared_files() {
                paths
                    .entry(self.path_key(path))
                    .or_default()
                    .insert(path.to_path_buf());
            }
        }
        paths.retain(|key, paths| paths.iter().any(|path| path != key.as_path()));
        paths
    }

    /// The text of `path`, read on the first request. A read failure is
    /// returned and not kept, so a later request reads again.
    pub(crate) fn source(&self, path: &Path) -> io::Result<Rc<ParsedSource>> {
        let key = self.path_key(path);
        if let Some(source) = self.sources.borrow().get(&key) {
            return Ok(Rc::clone(source));
        }
        #[cfg(test)]
        SOURCE_READ_ATTEMPTS.set(SOURCE_READ_ATTEMPTS.get() + 1);
        let source = Rc::new(ParsedSource::from(fs::read_to_string(path)?));
        self.sources.borrow_mut().insert(key, Rc::clone(&source));
        Ok(source)
    }

    /// The module map of every crate root under `source_root`, resolved on
    /// the first request.
    pub(crate) fn module_map(&self, source_root: &Path) -> Rc<ModuleMap> {
        let key = self.path_key(source_root);
        if let Some(module_map) = self.module_maps.borrow().get(&key) {
            return Rc::clone(module_map);
        }
        let module_map = Rc::new(ModuleMap::resolve(source_root, self));
        self.module_maps
            .borrow_mut()
            .insert(key, Rc::clone(&module_map));
        module_map
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::rc::Rc;

    use tempfile::tempdir;

    use super::ParsedSources;
    use crate::support;

    #[test]
    fn a_repeat_request_returns_the_same_source() {
        let temp_dir = tempdir().expect("create temp dir");
        let path = temp_dir.path().join("lib.rs");
        fs::write(&path, "pub(crate) fn run() {}\n").expect("write source");
        let parsed_sources = ParsedSources::default();

        let first_parsed_source = parsed_sources.source(&path).expect("read source");
        let repeated_parsed_source = parsed_sources
            .source(&temp_dir.path().join("./nested/../lib.rs"))
            .expect("read source again");

        assert!(Rc::ptr_eq(&first_parsed_source, &repeated_parsed_source));
        assert!(first_parsed_source.syntax().is_ok());
        #[cfg(unix)]
        {
            let alias = temp_dir.path().join("alias.rs");
            std::os::unix::fs::symlink(&path, &alias).expect("link source");
            let alias_source = parsed_sources.source(&alias).expect("read linked source");
            assert!(Rc::ptr_eq(&first_parsed_source, &alias_source));
        }
    }

    #[test]
    fn a_repeat_module_map_request_returns_the_same_map() {
        let temp_dir = tempdir().expect("create temp dir");
        let source_root = temp_dir.path().join("src");
        fs::create_dir_all(&source_root).expect("create source root");
        fs::write(source_root.join("lib.rs"), "").expect("write lib root");
        let parsed_sources = ParsedSources::default();

        let first_module_map = parsed_sources.module_map(&source_root);
        let repeated_module_map = parsed_sources.module_map(&source_root);

        assert!(Rc::ptr_eq(&first_module_map, &repeated_module_map));
        #[cfg(unix)]
        {
            let alias = temp_dir.path().join("linked_src");
            std::os::unix::fs::symlink(&source_root, &alias).expect("link source root");
            assert!(Rc::ptr_eq(
                &first_module_map,
                &parsed_sources.module_map(&alias)
            ));
        }
    }

    #[test]
    fn module_maps_record_literal_includes_of_all_packages() {
        let temp_dir = tempdir().expect("create temp dir");
        let root = temp_dir.path();
        support::write_fixture_files(
            root,
            &[
                (
                    "first/src/lib.rs",
                    concat!(
                        "#[path = \"../outside/mounted.rs\"] mod mounted;\n",
                        "std::include!(\"plain.rs\");\n",
                        "r#include!(\"raw.rs\");\n",
                        "include!(\"comma.rs\",);\n",
                        "include!(concat!(\"computed\", \".rs\"));\n",
                    ),
                ),
                ("first/outside/mounted.rs", "include!(\"beside.rs\");\n"),
                ("first/outside/beside.rs", ""),
                ("first/src/plain.rs", "include!(\"nested/inner.rs\");\n"),
                // The cycle must not keep the walk from its end.
                ("first/src/nested/inner.rs", "include!(\"../plain.rs\");\n"),
                ("first/src/raw.rs", ""),
                ("first/src/comma.rs", ""),
                ("first/src/computed.rs", ""),
                ("first/src/shared.rs", ""),
                (
                    "second/src/lib.rs",
                    "include!(\"../../first/src/shared.rs\");\n",
                ),
            ],
        )
        .expect("write fixture files");
        let parsed_sources = ParsedSources::default();
        parsed_sources.module_map(&root.join("first/src"));
        assert!(!parsed_sources.is_included(&root.join("first/src/shared.rs")));
        parsed_sources.module_map(&root.join("second/src"));

        for path in [
            "first/outside/beside.rs",
            "first/src/plain.rs",
            "first/src/nested/inner.rs",
            "first/src/raw.rs",
            "first/src/comma.rs",
            "first/src/shared.rs",
        ] {
            assert!(parsed_sources.is_included(&root.join(path)), "{path}");
        }
        for path in [
            "first/outside/mounted.rs",
            "first/src/computed.rs",
            "first/src/lib.rs",
        ] {
            assert!(!parsed_sources.is_included(&root.join(path)), "{path}");
        }
    }

    #[test]
    fn a_parse_error_is_kept_and_reported() {
        let temp_dir = tempdir().expect("create temp dir");
        let path = temp_dir.path().join("broken.rs");
        fs::write(&path, "fn broken( {\n").expect("write source");
        let parsed_sources = ParsedSources::default();

        let source = parsed_sources.source(&path).expect("read source");
        let first = source
            .syntax()
            .map(|_| ())
            .expect_err("parse fails")
            .to_string();
        let again = parsed_sources
            .source(&path)
            .expect("read source again")
            .syntax()
            .map(|_| ())
            .expect_err("parse still fails")
            .to_string();

        assert_eq!(first, again);
        assert_eq!(source.text(), "fn broken( {\n");
    }

    #[test]
    fn a_read_error_is_not_kept() {
        let temp_dir = tempdir().expect("create temp dir");
        let path = temp_dir.path().join("late.rs");
        let parsed_sources = ParsedSources::default();

        assert!(parsed_sources.source(&path).is_err());
        fs::write(&path, "fn late() {}\n").expect("write source");

        let source = parsed_sources
            .source(&path)
            .expect("read source after it exists");
        assert_eq!(source.text(), "fn late() {}\n");
    }

    #[test]
    fn a_fresh_cache_sees_a_rewritten_file() {
        let temp_dir = tempdir().expect("create temp dir");
        let path = temp_dir.path().join("lib.rs");
        fs::write(&path, "fn before() {}\n").expect("write source");
        let before_parsed_sources = ParsedSources::default();
        assert_eq!(
            before_parsed_sources
                .source(&path)
                .expect("read source")
                .text(),
            "fn before() {}\n"
        );

        fs::write(&path, "fn after() {}\n").expect("rewrite source");
        let after_parsed_sources = ParsedSources::default();

        assert_eq!(
            after_parsed_sources
                .source(&path)
                .expect("read rewritten source")
                .text(),
            "fn after() {}\n"
        );
    }
}
