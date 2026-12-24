use super::KeyBind;
use super::KeySequence;
use super::NavAction;
use super::ScopeMap;

/// The result of one key in a navigation sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavigationDispatch {
    /// The caller can try another handler.
    Unbound,
    /// A longer binding starts with these keys.
    Pending,
    /// The caller must dispatch this action to the focused pane.
    Action(NavAction),
}

/// The keys that can still complete a navigation binding.
#[derive(Default)]
pub struct NavigationChord {
    keys: Vec<KeyBind>,
}

impl NavigationChord {
    /// Discard the pending prefix when another handler takes a key.
    pub fn clear(&mut self) { self.keys.clear(); }

    /// Return true when no prefix awaits another key.
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.keys.is_empty() }

    /// Prefer a longer prefix. Retry the last key alone after a failed chord.
    #[must_use]
    pub fn dispatch(&mut self, scope: &ScopeMap<NavAction>, key: KeyBind) -> NavigationDispatch {
        self.keys.push(key);
        if scope.has_prefix(&self.keys) {
            return NavigationDispatch::Pending;
        }
        let sequence = KeySequence::new(std::mem::take(&mut self.keys));
        if let Some(action) = scope.action_for_sequence(&sequence) {
            return NavigationDispatch::Action(action);
        }
        if sequence.is_single() {
            return NavigationDispatch::Unbound;
        }
        if scope.has_prefix(&[key]) {
            self.keys.push(key);
            return NavigationDispatch::Pending;
        }
        scope
            .action_for(&key)
            .map_or(NavigationDispatch::Unbound, NavigationDispatch::Action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_wins_and_a_failed_chord_retries_the_last_key() {
        let mut scope = ScopeMap::new();
        let first = KeyBind::from('g');
        let second = KeyBind::from('j');
        scope.insert(first, NavAction::Up);
        scope.insert(KeySequence::new(vec![first, first]), NavAction::Up);
        scope.insert(second, NavAction::Down);
        let mut chord = NavigationChord::default();
        assert_eq!(chord.dispatch(&scope, first), NavigationDispatch::Pending);
        assert_eq!(
            chord.dispatch(&scope, first),
            NavigationDispatch::Action(NavAction::Up)
        );
        assert_eq!(chord.dispatch(&scope, first), NavigationDispatch::Pending);
        assert_eq!(
            chord.dispatch(&scope, second),
            NavigationDispatch::Action(NavAction::Down)
        );
        assert!(chord.is_empty());
    }
}
