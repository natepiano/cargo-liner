use ratatui::style::Color;

use super::Appearance;

/// The result of the terminal background probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalAppearance {
    /// The probe found the terminal appearance.
    Detected(Appearance),
    /// The probe could not determine the terminal appearance.
    Unavailable,
}

/// The application policy for the frame background.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackdropPolicy {
    /// Keep the terminal background unless the appearances differ.
    TransparentWhenCompatible,
    /// Always paint the theme background.
    Solid,
}

/// The background to paint behind all panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameBackdrop {
    /// Leave the terminal background visible.
    Transparent,
    /// Paint the frame with this color.
    Fill(Color),
}

/// Paint a solid background on a mismatch to keep the text readable.
/// A failed probe permits transparency.
#[must_use]
pub fn resolve_frame_backdrop(
    policy: BackdropPolicy,
    terminal: TerminalAppearance,
    resolved: Appearance,
    background: Color,
) -> FrameBackdrop {
    match (policy, terminal) {
        (BackdropPolicy::Solid, _) => FrameBackdrop::Fill(background),
        (BackdropPolicy::TransparentWhenCompatible, TerminalAppearance::Detected(actual))
            if actual != resolved =>
        {
            FrameBackdrop::Fill(background)
        },
        (BackdropPolicy::TransparentWhenCompatible, _) => FrameBackdrop::Transparent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paints_backdrop_only_when_solid_or_terminal_disagrees() {
        let resolve = |policy, terminal| {
            resolve_frame_backdrop(policy, terminal, Appearance::Dark, Color::Black)
        };
        let transparent = BackdropPolicy::TransparentWhenCompatible;
        assert_eq!(
            resolve(transparent, TerminalAppearance::Detected(Appearance::Dark)),
            FrameBackdrop::Transparent
        );
        assert_eq!(
            resolve(transparent, TerminalAppearance::Detected(Appearance::Light)),
            FrameBackdrop::Fill(Color::Black)
        );
        assert_eq!(
            resolve(transparent, TerminalAppearance::Unavailable),
            FrameBackdrop::Transparent
        );
        assert_eq!(
            resolve(BackdropPolicy::Solid, TerminalAppearance::Unavailable),
            FrameBackdrop::Fill(Color::Black)
        );
    }
}
