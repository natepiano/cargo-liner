use std::collections::HashMap;

use crate::project::AbsolutePath;

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum DispatchFreshness {
    Current,
    Stale,
}

/// Latest dispatch stamp for each checkout. The process-wide sequence
/// prevents a removed and recreated checkout from accepting old replies.
#[derive(Debug, Default)]
pub(crate) struct DispatchGenerations {
    by_checkout_root: HashMap<AbsolutePath, u64>,
    latest_dispatch:  u64,
}

impl DispatchGenerations {
    pub(crate) fn keys(&self) -> impl Iterator<Item = &AbsolutePath> {
        self.by_checkout_root.keys()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize { self.by_checkout_root.len() }

    #[cfg(test)]
    pub(crate) fn contains_key(&self, root: &AbsolutePath) -> bool {
        self.by_checkout_root.contains_key(root)
    }

    pub(super) fn retain_checkouts(&mut self, mut is_active: impl FnMut(&AbsolutePath) -> bool) {
        self.by_checkout_root.retain(|root, _| is_active(root));
    }

    pub(super) fn remove_checkout(&mut self, root: &AbsolutePath) {
        self.by_checkout_root.remove(root);
    }

    /// Bump the dispatch generation for `workspace_root` and return the new
    /// value. Callers should stamp the spawned work with this value and use
    /// [`Self::dispatch_freshness`] at merge time.
    pub(super) fn next_generation(&mut self, workspace_root: &AbsolutePath) -> u64 {
        self.latest_dispatch = self.latest_dispatch.saturating_add(1);
        self.by_checkout_root
            .insert(workspace_root.clone(), self.latest_dispatch);
        self.latest_dispatch
    }

    /// Return [`DispatchFreshness::Current`] when `generation` matches the latest dispatch for
    /// `workspace_root`. Discard stale arrivals.
    pub(super) fn dispatch_freshness(
        &self,
        workspace_root: &AbsolutePath,
        generation: u64,
    ) -> DispatchFreshness {
        if self.by_checkout_root.get(workspace_root).copied() == Some(generation) {
            DispatchFreshness::Current
        } else {
            DispatchFreshness::Stale
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn next_generation_is_strictly_monotonic() {
        let mut dispatch_generations = DispatchGenerations::default();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let g1 = dispatch_generations.next_generation(&root);
        let g2 = dispatch_generations.next_generation(&root);
        let g3 = dispatch_generations.next_generation(&root);
        assert!(g1 < g2 && g2 < g3);
    }

    #[test]
    fn dispatch_freshness_rejects_stale_stamps() {
        let mut dispatch_generations = DispatchGenerations::default();
        let root = AbsolutePath::from(PathBuf::from("/ws"));
        let gen_a = dispatch_generations.next_generation(&root);
        assert_eq!(
            dispatch_generations.dispatch_freshness(&root, gen_a),
            DispatchFreshness::Current
        );
        let _ = dispatch_generations.next_generation(&root);
        assert_eq!(
            dispatch_generations.dispatch_freshness(&root, gen_a),
            DispatchFreshness::Stale,
            "older generation no longer current after a new dispatch"
        );
    }
}
