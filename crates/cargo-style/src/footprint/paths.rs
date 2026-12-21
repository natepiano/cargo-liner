//! Collect distinct footprint paths and check reservation overlaps.

use std::collections::HashSet;

#[derive(Default)]
pub(super) struct FootprintPaths {
    pub(super) paths: Vec<String>,
    seen:             HashSet<String>,
}

impl FootprintPaths {
    pub(super) fn add(&mut self, path: &str) {
        if self.seen.insert(path.to_owned()) {
            self.paths.push(path.to_owned());
        }
    }
}

pub(crate) fn under(path: &str, directory: &str) -> bool {
    directory == "."
        || path == directory
        || path
            .strip_prefix(directory.trim_end_matches('/'))
            .is_some_and(|part| part.starts_with('/'))
}

#[derive(Clone, Default)]
pub(crate) struct OpenTicketReservations {
    pub(super) paths: HashSet<String>,
    pub(super) roots: HashSet<String>,
}

impl OpenTicketReservations {
    pub(crate) fn overlaps(&self, paths: &HashSet<String>, roots: &[&str]) -> HashSet<String> {
        paths
            .iter()
            .filter(|path| self.contains(path.as_str()))
            .cloned()
            .chain(
                self.paths
                    .iter()
                    .filter(|path| roots.iter().any(|root| under(path, root)))
                    .cloned(),
            )
            .chain(roots.iter().flat_map(|root| {
                self.roots.iter().filter_map(move |saved| {
                    if under(saved, root) {
                        Some(saved.clone())
                    } else if under(root, saved) {
                        Some((*root).to_owned())
                    } else {
                        None
                    }
                })
            }))
            .collect()
    }

    pub(crate) fn contains(&self, path: &str) -> bool {
        self.paths.contains(path) || covers_crate(path, &self.roots)
    }
}

pub(super) fn covers_crate<'a>(path: &str, roots: impl IntoIterator<Item = &'a String>) -> bool {
    roots.into_iter().any(|root| under(path, root))
}
