//! Retain file measurements while their project owns them. Walks still apply
//! current ignore rules; unchanged files reuse counts instead of parser buffers.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;

pub(super) use tui_pane::SourceFileMeasurements;

use super::language_stats::LanguageMeasurements;
use super::test_counts::TestMeasurements;
use crate::project::AbsolutePath;

#[derive(Default)]
pub(crate) struct SourceMeasurements {
    submodule_owners: Mutex<HashMap<AbsolutePath, AbsolutePath>>,
    languages:        Mutex<HashMap<AbsolutePath, Arc<Mutex<LanguageMeasurements>>>>,
    tests:            Mutex<HashMap<AbsolutePath, Arc<Mutex<TestMeasurements>>>>,
}

impl SourceMeasurements {
    pub(super) fn languages(&self, root: &AbsolutePath) -> Arc<Mutex<LanguageMeasurements>> {
        self.languages.lock().map_or_else(
            |_| Arc::default(),
            |mut roots| Arc::clone(roots.entry(root.clone()).or_default()),
        )
    }

    pub(super) fn tests(&self, root: &AbsolutePath) -> Arc<Mutex<TestMeasurements>> {
        self.tests.lock().map_or_else(
            |_| Arc::default(),
            |mut roots| Arc::clone(roots.entry(root.clone()).or_default()),
        )
    }

    pub(crate) fn replace_submodules(&self, parent: &AbsolutePath, children: &[AbsolutePath]) {
        let mut owners = self
            .submodule_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let removed: Vec<_> = owners
            .iter()
            .filter(|(child, owner)| *owner == parent && !children.contains(child))
            .map(|(child, _)| child.clone())
            .collect();
        owners.retain(|_, owner| owner != parent);
        for child in children {
            owners.insert(child.clone(), parent.clone());
        }
        if let Ok(mut languages) = self.languages.lock() {
            for child in &removed {
                languages.remove(child);
            }
        }
        if let Ok(mut tests) = self.tests.lock() {
            for child in &removed {
                tests.remove(child);
            }
        }
        drop(owners);
    }

    pub(crate) fn retain_projects(&self, mut owns: impl FnMut(&AbsolutePath) -> bool) {
        let mut owners = self
            .submodule_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        owners.retain(|_, parent| owns(parent));
        if let Ok(mut languages) = self.languages.lock() {
            languages.retain(|root, _| owns(root) || owners.contains_key(root));
        }
        if let Ok(mut tests) = self.tests.lock() {
            tests.retain(|root, _| owns(root) || owners.contains_key(root));
        }
        drop(owners);
    }

    #[cfg(test)]
    pub(crate) fn observe_test_owner_for_test(&self, root: &AbsolutePath) { self.tests(root); }

    #[cfg(test)]
    pub(crate) fn has_test_owner_for_test(&self, root: &AbsolutePath) -> bool {
        self.tests
            .lock()
            .is_ok_and(|roots| roots.contains_key(root))
    }

    #[cfg(test)]
    pub(crate) fn has_submodule_owner_for_test(&self, child: &AbsolutePath) -> bool {
        self.submodule_owners
            .lock()
            .is_ok_and(|owners| owners.contains_key(child))
    }

    #[cfg(test)]
    pub(crate) fn has_language_owner_for_test(&self, root: &AbsolutePath) -> bool {
        self.languages
            .lock()
            .is_ok_and(|roots| roots.contains_key(root))
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    #[test]
    fn submodule_counts_follow_the_declared_parent_until_details_resolve() {
        let parent = AbsolutePath::from("/tmp/source-owner");
        let children = [parent.join("sub-a").into(), parent.join("sub-b").into()];
        let measurements = SourceMeasurements::default();
        measurements.replace_submodules(&parent, &children);
        for child in &children {
            measurements.tests(child);
        }
        measurements.retain_projects(|root| root == &parent);
        for child in &children {
            assert!(measurements.has_test_owner_for_test(child));
        }
        measurements.replace_submodules(&parent, &children[1..]);
        assert!(!measurements.has_test_owner_for_test(&children[0]));
        assert!(measurements.has_test_owner_for_test(&children[1]));
        measurements.retain_projects(|_| false);
        assert!(!measurements.has_test_owner_for_test(&children[1]));
    }

    #[test]
    fn retired_project_owners_do_not_accumulate() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let owners = SourceMeasurements::default();
        for index in 0..128 {
            let root = AbsolutePath::from(directory.path().join(index.to_string()));
            owners.languages(&root);
            owners.tests(&root);
            owners.retain_projects(|path| path == &root);
        }
        assert_eq!(
            owners
                .languages
                .lock()
                .map_err(|error| io::Error::other(error.to_string()))?
                .len(),
            1
        );
        assert_eq!(
            owners
                .tests
                .lock()
                .map_err(|error| io::Error::other(error.to_string()))?
                .len(),
            1
        );
        owners.retain_projects(|_| false);
        assert!(
            owners
                .languages
                .lock()
                .map_err(|error| io::Error::other(error.to_string()))?
                .is_empty()
        );
        assert!(
            owners
                .tests
                .lock()
                .map_err(|error| io::Error::other(error.to_string()))?
                .is_empty()
        );
        Ok(())
    }
}
