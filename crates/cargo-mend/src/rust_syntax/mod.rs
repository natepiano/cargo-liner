mod attribute_build_gate;
mod attribute_test_gate;
mod generated_sources;
mod identifier_character;
mod lexical_regions;
mod module_map;
mod parsed_sources;
mod path_anchor;
mod source_path_key;

use std::ffi::OsStr;
use std::path::Path;

pub(crate) use attribute_build_gate::AttributeBuildGate;
pub(crate) use attribute_build_gate::CfgPredicate;
pub(crate) use attribute_build_gate::attribute_build_gate;
pub(crate) use attribute_build_gate::parse_cfg_predicates;
pub(crate) use attribute_test_gate::AttributeTestGate;
pub(crate) use attribute_test_gate::attribute_test_gate;
pub(crate) use generated_sources::SourceOwnership;
pub(crate) use generated_sources::SourceOwnershipClassifier;
pub(crate) use identifier_character::IdentifierCharacter;
pub(crate) use identifier_character::identifier_character;
pub(crate) use lexical_regions::LexicalRegions;
pub(crate) use lexical_regions::SourceEndpoint;
pub(crate) use module_map::FileModulePath;
pub(crate) use module_map::ModuleDirectories;
pub(crate) use module_map::ModuleMap;
pub(crate) use parsed_sources::ParsedSource;
pub(crate) use parsed_sources::ParsedSources;
pub(crate) use path_anchor::PathAnchor;
pub(crate) use path_anchor::leading_super_count;
pub(crate) use path_anchor::trim_leading_self;
pub(crate) use source_path_key::SourcePathKey;
use syn::Meta;
use syn::MetaList;
use syn::Token;
use syn::punctuated::Punctuated;

enum ModuleFileKind<'a> {
    Root,
    DirectoryModule(&'a Path),
    NamedModule(&'a Path),
}

impl<'a> From<&'a Path> for ModuleFileKind<'a> {
    fn from(path: &'a Path) -> Self {
        match path.file_name().and_then(OsStr::to_str) {
            Some("lib.rs" | "main.rs") => Self::Root,
            Some("mod.rs") => Self::DirectoryModule(path),
            _ => Self::NamedModule(path),
        }
    }
}

impl<'a> ModuleFileKind<'a> {
    fn child_boundary_name(self) -> Option<&'a str> {
        match self {
            Self::Root => None,
            Self::DirectoryModule(path) => path.parent()?.file_name()?.to_str(),
            Self::NamedModule(path) => path.file_stem()?.to_str(),
        }
    }

    fn file_module_name(self) -> Option<&'a str> {
        match self {
            Self::Root | Self::DirectoryModule(_) => None,
            Self::NamedModule(path) => path.file_stem()?.to_str(),
        }
    }
}

/// The comma-separated `Meta` items inside an attribute list such as
/// `cfg(...)` or `cfg_attr(...)`.
fn parse_meta_list(meta_list: &MetaList) -> syn::Result<Punctuated<Meta, Token![,]>> {
    meta_list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
}

fn file_module_path(source_root: &Path, path: &Path) -> Option<Vec<String>> {
    let relative_path = path.strip_prefix(source_root).ok()?;
    let mut result: Vec<String> = relative_path
        .parent()
        .into_iter()
        .flat_map(Path::iter)
        .filter_map(|segment| segment.to_str().map(str::to_string))
        .collect();

    if let Some(name) = module_name_for_file_module_path(path) {
        result.push(name.to_string());
    }

    Some(result)
}

pub(crate) fn module_name_for_child_boundary_file(child_file: &Path) -> Option<&str> {
    ModuleFileKind::from(child_file).child_boundary_name()
}

fn module_name_for_file_module_path(path: &Path) -> Option<&str> {
    ModuleFileKind::from(path).file_module_name()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::ModuleFileKind;
    use super::file_module_path;
    use super::module_name_for_child_boundary_file;

    const SOURCE_ROOT: &str = "/repo/src";
    const CHILD_FILE_PATH: &str = "/repo/src/outer/child.rs";
    const CHILD_DIRECTORY_MODULE_PATH: &str = "/repo/src/outer/child/mod.rs";
    const LIBRARY_ROOT_FILE_PATH: &str = "/repo/src/lib.rs";
    const BINARY_ROOT_FILE_PATH: &str = "/repo/src/main.rs";
    const OUTER_MODULE_NAME: &str = "outer";
    const CHILD_MODULE_NAME: &str = "child";

    #[test]
    fn module_file_kinds_preserve_boundary_and_module_path_names() {
        for (path, boundary, module) in [
            ("/repo/src/main.rs", None, None),
            ("/repo/src/lib.rs", None, None),
            ("/repo/src/child/mod.rs", Some("child"), None),
            ("/repo/src/child.rs", Some("child"), Some("child")),
            ("mod.rs", None, None),
            ("", None, None),
        ] {
            assert_eq!(
                ModuleFileKind::from(Path::new(path)).child_boundary_name(),
                boundary
            );
            assert_eq!(
                ModuleFileKind::from(Path::new(path)).file_module_name(),
                module
            );
        }
    }

    #[test]
    fn file_module_path_includes_leaf_file_name() {
        let source_root = Path::new(SOURCE_ROOT);
        let path = Path::new(CHILD_FILE_PATH);
        assert_eq!(
            file_module_path(source_root, path),
            Some(vec![
                OUTER_MODULE_NAME.to_string(),
                CHILD_MODULE_NAME.to_string()
            ])
        );
    }

    #[test]
    fn file_module_path_uses_parent_dir_for_module_rs() {
        let source_root = Path::new(SOURCE_ROOT);
        let path = Path::new(CHILD_DIRECTORY_MODULE_PATH);
        assert_eq!(
            file_module_path(source_root, path),
            Some(vec![
                OUTER_MODULE_NAME.to_string(),
                CHILD_MODULE_NAME.to_string()
            ])
        );
    }

    #[test]
    fn file_module_path_treats_lib_rs_as_root() {
        let source_root = Path::new(SOURCE_ROOT);
        let path = Path::new(LIBRARY_ROOT_FILE_PATH);
        assert_eq!(file_module_path(source_root, path), Some(Vec::new()));
    }

    #[test]
    fn file_module_path_treats_main_rs_as_root() {
        let source_root = Path::new(SOURCE_ROOT);
        let path = Path::new(BINARY_ROOT_FILE_PATH);
        assert_eq!(file_module_path(source_root, path), Some(Vec::new()));
    }

    #[test]
    fn child_boundary_name_for_module_rs_is_parent_dir() {
        let path = Path::new(CHILD_DIRECTORY_MODULE_PATH);
        assert_eq!(
            module_name_for_child_boundary_file(path),
            Some(CHILD_MODULE_NAME)
        );
    }

    #[test]
    fn child_boundary_name_for_leaf_file_is_stem() {
        let path = Path::new(CHILD_FILE_PATH);
        assert_eq!(
            module_name_for_child_boundary_file(path),
            Some(CHILD_MODULE_NAME)
        );
    }

    #[test]
    fn child_boundary_name_for_root_file_is_none() {
        let path = Path::new(LIBRARY_ROOT_FILE_PATH);
        assert_eq!(module_name_for_child_boundary_file(path), None);
    }
}
