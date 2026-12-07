use serde::Deserialize;
use serde::Serialize;

use crate::NavAction;

/// Controls whether a vertical step at a list edge moves focus to the adjacent pane.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "bool", into = "bool")]
pub enum EdgeScroll {
    /// Keep focus on the current pane.
    #[default]
    Stops,
    /// Move focus to the adjacent pane.
    AdvancesPane,
}

impl EdgeScroll {
    /// Returns the focus movement for a navigation action at the list edge.
    #[must_use]
    pub const fn focus_at_edge(self, action: NavAction) -> EdgeAdvance {
        match (self, action) {
            (Self::AdvancesPane, NavAction::Up) => EdgeAdvance::Previous,
            (Self::AdvancesPane, NavAction::Down) => EdgeAdvance::Next,
            _ => EdgeAdvance::Stay,
        }
    }
}

impl From<bool> for EdgeScroll {
    fn from(enabled: bool) -> Self {
        if enabled {
            Self::AdvancesPane
        } else {
            Self::Stops
        }
    }
}

impl From<EdgeScroll> for bool {
    fn from(edge_scroll: EdgeScroll) -> Self { matches!(edge_scroll, EdgeScroll::AdvancesPane) }
}

/// Focus movement when a vertical step leaves a list cursor at its edge.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EdgeAdvance {
    /// Keep focus on the current pane.
    Stay,
    /// Move focus to the next pane in tab order.
    Next,
    /// Move focus to the previous pane in tab order.
    Previous,
}
