use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Context;
use anyhow::Result;

use super::parent_boundary::ParentBoundaryKey;
use crate::fixes::facade_redirect;
use crate::fixes::facade_redirect::FacadeRedirect;
use crate::fixes::facade_redirect::ModuleAliases;
use crate::fixes::facade_redirect::RedirectTarget;
use crate::fixes::imports::OwnedFix;
use crate::fixes::imports::UseFix;
use crate::rust_syntax::ParsedSources;

/// A parent module file whose export boundary has an enclosing directory.
/// Subtree rewriting needs that directory to find the callers of the re-export;
/// a boundary without one cannot support a validated pub-use plan.
pub(super) struct ParentModuleFile {
    boundary:  ParentBoundaryKey,
    directory: PathBuf,
}

impl ParentModuleFile {
    pub(super) fn new(boundary: ParentBoundaryKey) -> Result<Self> {
        let directory = boundary
            .parent_module
            .parent()
            .context("candidate parent boundary had no parent directory")?
            .to_path_buf();
        Ok(Self {
            boundary,
            directory,
        })
    }

    pub(super) const fn boundary(&self) -> &ParentBoundaryKey { &self.boundary }

    fn path(&self) -> &Path { &self.boundary.parent_module }

    fn directory(&self) -> &Path { &self.directory }
}

pub(super) struct ValidatedPubUsePlan {
    pub(super) parent_boundary:    ParentModuleFile,
    pub(super) child_file:         PathBuf,
    pub(super) child_module:       String,
    pub(super) exported_name:      String,
    pub(super) parent_module_path: Vec<String>,
    pub(super) target_item_path:   Vec<String>,
    pub(super) child_narrowing:    UseFix,
}

/// The caller edits of a set of plans.
#[derive(Default)]
pub(super) struct SubtreeImportRewrite {
    pub(super) fixes:    Vec<OwnedFix>,
    /// Indexes of the plans that a caller path in a block can name. That caller stays, so the
    /// re-export must stay.
    pub(super) declined: BTreeSet<usize>,
}

pub(super) fn rewrite_subtree_imports_for_plans(
    plans: &[ValidatedPubUsePlan],
    parsed_sources: &ParsedSources,
) -> Result<SubtreeImportRewrite> {
    let mut plan_groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for (index, plan) in plans.iter().enumerate() {
        plan_groups
            .entry((
                plan.parent_boundary.path(),
                plan.parent_boundary.directory(),
            ))
            .or_default()
            .push((index, plan));
    }

    let mut rewrite = SubtreeImportRewrite::default();
    for ((parent_module, parent_dir), parent_plans) in plan_groups {
        let source_root = facade_redirect::find_source_root(parent_module).with_context(|| {
            format!(
                "failed to determine src root for parent boundary {}",
                parent_module.display()
            )
        })?;
        let module_map = parsed_sources.module_map(&source_root);
        let facade_redirects = parent_plans
            .iter()
            .map(|(_, plan)| facade_redirect(plan))
            .collect::<Vec<_>>();
        for file in rust_source_files(parent_dir)? {
            if file == parent_module {
                continue;
            }
            if parent_plans.iter().any(|(_, plan)| plan.child_file == file) {
                continue;
            }
            let Some(module_path) = module_map.scannable_module_path(&source_root, &file)? else {
                continue;
            };
            let callers = facade_redirect::redirect_callers_in_file(
                &file,
                parsed_sources,
                module_path,
                &facade_redirects,
                &ModuleAliases::default(),
            )?;
            rewrite
                .declined
                .extend(callers.declined.iter().map(|&index| parent_plans[index].0));
            rewrite
                .fixes
                .extend(callers.fixes.into_iter().map(|mut owned| {
                    for index in &mut owned.facts {
                        *index = parent_plans[*index].0;
                    }
                    owned
                }));
        }
    }

    Ok(rewrite)
}

/// Callers inside the parent's subtree stop reaching the item through the
/// parent's `pub use` and name the declaring child module instead.
fn facade_redirect(plan: &ValidatedPubUsePlan) -> FacadeRedirect {
    let mut facade_path = plan.parent_module_path.clone();
    facade_path.push(plan.exported_name.clone());
    FacadeRedirect {
        facade_path,
        target: RedirectTarget::Everywhere(plan.target_item_path.clone()),
        unchanged_module: None,
    }
}

fn rust_source_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    collect_rust_source_files(dir, &mut files)?;
    Ok(files)
}

enum SourceEntryKind {
    Directory,
    RustFile,
    Other,
}

impl From<&Path> for SourceEntryKind {
    fn from(path: &Path) -> Self {
        if path.is_dir() {
            Self::Directory
        } else if path.extension().and_then(OsStr::to_str) == Some("rs") {
            Self::RustFile
        } else {
            Self::Other
        }
    }
}

fn collect_rust_source_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)
        .with_context(|| format!("failed to read source directory {}", dir.display()))?
    {
        let dir_entry = entry?;
        let path = dir_entry.path();
        match SourceEntryKind::from(path.as_path()) {
            SourceEntryKind::Directory => collect_rust_source_files(&path, files)?,
            SourceEntryKind::RustFile => files.push(path),
            SourceEntryKind::Other => {},
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::path::PathBuf;

    use super::ParentModuleFile;
    use crate::fixes::pub_use_fixes::parent_boundary::ParentBoundaryKey;

    #[test]
    fn parent_module_files_require_an_enclosing_directory() -> anyhow::Result<()> {
        for path in [Path::new(""), Path::new("/")] {
            let result = ParentModuleFile::new(ParentBoundaryKey {
                parent_module: path.to_path_buf(),
                item_start:    3,
                item_end:      17,
            });
            assert_eq!(
                result.err().map(|error| error.to_string()).as_deref(),
                Some("candidate parent boundary had no parent directory")
            );
        }
        for (path, directory) in [("src/lib.rs", "src"), ("lib.rs", "")] {
            let boundary = ParentBoundaryKey {
                parent_module: PathBuf::from(path),
                item_start:    3,
                item_end:      17,
            };
            let parent = ParentModuleFile::new(boundary.clone())?;
            assert_eq!(parent.boundary(), &boundary);
            assert_eq!(parent.path(), Path::new(path));
            assert_eq!(parent.directory(), Path::new(directory));
        }
        Ok(())
    }

    #[test]
    fn source_collection_recurses_through_directories_with_rust_extensions() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let nested = dir.path().join("nested.rs");
        std::fs::create_dir(&nested)?;
        std::fs::write(nested.join("child.rs"), "")?;
        std::fs::write(dir.path().join("root.rs"), "")?;
        std::fs::write(dir.path().join("notes.txt"), "")?;
        let mut files = super::rust_source_files(dir.path())?;
        files.sort();
        let mut expected = vec![nested.join("child.rs"), dir.path().join("root.rs")];
        expected.sort();
        assert_eq!(files, expected);
        Ok(())
    }
}
