//! `SettingsPane`: framework-owned settings overlay.
//!
//! Lives behind [`Framework::settings_pane`](crate::Framework). Owns the
//! `EditState` machine and the inherent action surface (`defaults`,
//! `handle_key`, `mode`, `bar_slots`, `editor_target`). The binary's
//! settings overlay input path routes through this pane.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::path::PathBuf;

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::Position;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::Action;
use crate::AppContext;
use crate::BarRegion;
use crate::BarSlot;
use crate::Bindings;
use crate::KeyBind;
use crate::KeyOutcome;
use crate::Mode;
use crate::NavAction;
use crate::OverlayAction;
use crate::PaneFocusState;
use crate::PaneSelectionState;
use crate::SettingsRow;
use crate::SettingsRowIdentity;
use crate::SettingsRowKind;
use crate::SettingsRowPayload;
use crate::Viewport;
use crate::constants::ELISION;
use crate::wrap;

/// Command produced by [`SettingsPane::handle_text_input`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsCommand {
    /// No commit/cancel command was produced.
    None,
    /// Apply the current edit buffer.
    Save,
    /// Cancel the current edit.
    Cancel,
}

/// Selection target of a rendered settings line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsLineTarget {
    /// The line belongs to this app-owned row, including its continuations.
    Row(SettingsRowPayload),
    /// The line is a section heading or other decoration.
    Decoration,
    /// The requested line lies outside the rendered content.
    OutsideContent,
}

/// Settings row selected by a screen position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsRowHit {
    /// The position lands on this selectable row.
    Row(usize),
    /// The position does not land on any selectable row.
    Missed,
}

/// First rendered line belonging to a settings selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsSelectionLine {
    /// The selection starts at this rendered line.
    Rendered(usize),
    /// The selection has no line in the current render.
    NotRendered,
}

/// Styling and layout inputs for [`SettingsPane::render_rows`].
#[derive(Clone, Copy, Debug)]
pub struct SettingsRenderOptions<'a> {
    /// Settings pane focus state for selection styling.
    pub focus:                 PaneFocusState,
    /// Inline error for the selected row.
    pub inline_error:          Option<&'a str>,
    /// Available content width inside the popup.
    pub content_width:         usize,
    /// Section header indentation.
    pub section_header_indent: &'a str,
    /// Selectable row indentation.
    pub section_item_indent:   &'a str,
    /// Section title style.
    pub title_style:           Style,
    /// Row label style.
    pub label_style:           Style,
    /// Low-emphasis style.
    pub muted_style:           Style,
    /// Enabled toggle style.
    pub success_style:         Style,
    /// Disabled toggle / warning style.
    pub error_style:           Style,
    /// Inline validation error style.
    pub inline_error_style:    Style,
    /// Active selected row overlay style.
    pub active_style:          Style,
    /// Remembered selected row overlay style.
    pub remembered_style:      Style,
    /// Hovered row overlay style.
    pub hovered_style:         Style,
}

/// Render output from [`SettingsPane::render_rows`].
pub struct SettingsRender {
    /// Renderable text lines.
    pub lines:            Vec<Line<'static>>,
    /// Number of selectable rows.
    pub selectable_count: usize,
}

/// Editor sub-state for the settings overlay.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum EditState {
    /// Default browse mode — the user is paging through settings.
    Browse,
    /// The user is typing a new value into the focused setting.
    Editing,
}

/// Scroll offset of the settings content currently drawn on screen.
enum DrawnScrollOffset {
    /// No settings content has been drawn yet.
    Undrawn,
    /// The most recent content draw uses this offset.
    Drawn(usize),
}

/// Framework-owned settings overlay.
///
/// Held inline on [`Framework<Ctx>`](crate::Framework) and reached via
/// `framework.settings_pane`. The dispatcher consults
/// [`Framework::overlay`](crate::Framework::overlay) before routing
/// keys here.
pub struct SettingsPane {
    edit_state:          EditState,
    editor_target:       Option<PathBuf>,
    viewport:            Viewport,
    drawn_scroll_offset: DrawnScrollOffset,
    line_targets:        Vec<SettingsLineTarget>,
    row_lines:           BTreeMap<usize, Range<usize>>,
    edit_buffer:         String,
    edit_cursor:         usize,
    /// Render-time focus snapshot stamped by the embedding crate's
    /// overlay dispatcher right before [`crate::Renderable::render`]
    /// runs. See [`crate::overlays::KeymapPane::focus`] for the
    /// matching pattern.
    pub focus:           crate::RenderFocus,
}

impl SettingsPane {
    /// Construct a fresh overlay in `EditState::Browse`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            edit_state:          EditState::Browse,
            editor_target:       None,
            viewport:            Viewport::new(),
            drawn_scroll_offset: DrawnScrollOffset::Undrawn,
            line_targets:        Vec::new(),
            row_lines:           BTreeMap::new(),
            edit_buffer:         String::new(),
            edit_cursor:         0,
            focus:               crate::RenderFocus::inactive(),
        }
    }

    /// Default key bindings for the overlay's local actions. The
    /// keymap builder can fold these through overlay registration so
    /// TOML overrides apply to the overlay, not just app panes.
    #[must_use]
    pub fn defaults() -> Bindings<OverlayAction> {
        crate::bindings! {
            KeyCode::Enter => OverlayAction::StartEdit,
            KeyCode::Esc   => OverlayAction::Cancel,
        }
    }

    /// Consume one keypress. Always returns
    /// [`KeyOutcome::Consumed`] — the overlay short-circuits all input
    /// when open. Resolves `bind` against [`Self::defaults`] and flips
    /// `EditState` accordingly: `StartEdit` enters `EditState::Editing`
    /// from `Browse`; `Cancel` returns to `Browse`. Per-setting buffer
    /// mutation lives on this pane; [`Self::handle_text_input`] returns
    /// the command the embedding application applies after the framework
    /// borrow ends.
    pub fn handle_key(&mut self, bind: &KeyBind) -> KeyOutcome {
        if let Some(action) = Self::defaults().into_scope_map().action_for(bind) {
            match action {
                OverlayAction::StartEdit => self.enter_editing(),
                OverlayAction::Cancel => self.enter_browse(),
            }
        }
        KeyOutcome::Consumed
    }

    /// Mark the overlay as actively editing text. Binaries call this
    /// after their settings row dispatcher decides the selected row
    /// owns a text buffer.
    pub const fn enter_editing(&mut self) {
        if matches!(self.edit_state, EditState::Browse) {
            self.edit_state = EditState::Editing;
        }
    }

    /// Enter edit mode with an initial value.
    pub fn begin_editing(&mut self, value: String) {
        self.edit_cursor = value.len();
        self.edit_buffer = value;
        self.enter_editing();
    }

    /// Return the overlay to browse mode after saving, cancelling, or
    /// closing an edit.
    pub fn enter_browse(&mut self) {
        self.edit_state = EditState::Browse;
        self.edit_buffer.clear();
        self.edit_cursor = 0;
    }

    /// Whether the pane is actively editing text.
    #[must_use]
    pub const fn is_editing(&self) -> bool { matches!(self.edit_state, EditState::Editing) }

    /// Borrow the edit buffer.
    #[must_use]
    pub fn edit_buffer(&self) -> &str { &self.edit_buffer }

    /// Borrow the text currently being edited.
    #[must_use]
    pub fn edited_text(&self) -> &str { &self.edit_buffer }

    /// Edit cursor byte offset.
    #[must_use]
    pub const fn edit_cursor(&self) -> usize { self.edit_cursor }

    /// Replace the edit buffer and cursor.
    pub fn set_edit_buffer(&mut self, value: String, cursor: usize) {
        self.edit_cursor = cursor.min(value.len());
        self.edit_buffer = value;
    }

    /// Joint mutable handles on the edit buffer and cursor.
    pub const fn edit_parts_mut(&mut self) -> (&mut String, &mut usize) {
        (&mut self.edit_buffer, &mut self.edit_cursor)
    }

    /// Borrow the framework-owned viewport state.
    #[must_use]
    pub const fn viewport(&self) -> &Viewport { &self.viewport }

    /// Set the drawn content area and its visible row count without changing selection.
    pub fn set_content_area(&mut self, area: Rect) {
        self.viewport.set_content_area(area);
        self.viewport.set_viewport_rows(usize::from(area.height));
    }

    /// Set the live scroll offset without changing the selected row or the last drawn offset.
    pub const fn set_scroll_offset(&mut self, offset: usize) {
        self.viewport.set_scroll_offset(offset);
    }

    /// Update the hovered row without changing the selected row.
    pub const fn set_hovered(&mut self, row: Option<usize>) { self.viewport.set_hovered(row); }

    /// Register selectable rows before navigation, including before the first draw.
    /// The last painted line map and click offset remain valid until repaint.
    pub fn set_row_count(&mut self, count: usize) {
        self.change_selection(|viewport| viewport.set_len(count));
        self.viewport.set_content_height(self.line_targets.len());
    }

    /// Store rendered-line to setting-row targets for hit testing.
    pub fn set_line_targets(&mut self, targets: Vec<SettingsLineTarget>) {
        self.row_lines.clear();
        for (line, target) in targets.iter().enumerate() {
            if let SettingsLineTarget::Row(target) = target {
                self.row_lines
                    .entry(target.get())
                    .or_insert(line..line + 1)
                    .end = line + 1;
            }
        }
        self.line_targets = targets;
        self.viewport.set_content_height(self.line_targets.len());
    }

    /// Return the setting row target for a rendered line index.
    #[must_use]
    pub fn line_target(&self, line: usize) -> SettingsLineTarget {
        self.line_targets
            .get(line)
            .copied()
            .unwrap_or(SettingsLineTarget::OutsideContent)
    }

    /// Selectable row at screen `pos`, or [`SettingsRowHit::Missed`] for
    /// decoration, an unrendered pane, or a position outside its content.
    #[must_use]
    pub fn row_at(&self, pos: Position) -> SettingsRowHit {
        let DrawnScrollOffset::Drawn(offset) = self.drawn_scroll_offset else {
            return SettingsRowHit::Missed;
        };
        let inner = self.viewport.content_area();
        if inner.width == 0 || inner.height == 0 || !inner.contains(pos) {
            return SettingsRowHit::Missed;
        }
        let line_index = offset.saturating_add(usize::from(pos.y.saturating_sub(inner.y)));
        match self.line_target(line_index) {
            SettingsLineTarget::Row(target) => SettingsRowHit::Row(target.get()),
            SettingsLineTarget::Decoration | SettingsLineTarget::OutsideContent => {
                SettingsRowHit::Missed
            },
        }
    }

    /// Return the first rendered line for a setting row target.
    #[must_use]
    pub fn line_for_selection(&self, selection: usize) -> SettingsSelectionLine {
        self.row_lines
            .get(&selection)
            .map_or(SettingsSelectionLine::NotRendered, |lines| {
                SettingsSelectionLine::Rendered(lines.start)
            })
    }

    /// Preserve the scroll offset while keeping the selected row visible.
    ///
    /// Call after setting the viewport's content area and visible row count.
    /// Rows shorter than the viewport remain fully visible; taller rows keep
    /// the currently visible continuation lines until navigation moves them.
    pub fn update_scroll(&mut self) {
        let height = self.viewport.visible_rows();
        let max_offset = self.line_targets.len().saturating_sub(height);
        let mut offset = self.viewport.scroll_offset().min(max_offset);
        self.viewport.set_content_height(self.line_targets.len());
        if height == 0 {
            self.viewport.set_scroll_offset(offset);
            return;
        }
        if let Some(lines) = self.row_lines.get(&self.viewport.pos()) {
            if lines.len() <= height {
                offset = offset
                    .min(lines.start)
                    .max(lines.end.saturating_sub(height));
            } else if lines.start >= offset.saturating_add(height) {
                offset = lines.start;
            } else if lines.end <= offset {
                offset = lines.end.saturating_sub(height);
            }
        }
        self.viewport.set_scroll_offset(offset.min(max_offset));
    }

    /// Select a row without losing a visible continuation of that row.
    ///
    /// Moving to another row drops an edit in progress unsaved: the
    /// text belongs to the row it was opened on, and committing it
    /// would write it into whichever row is selected at the time.
    pub fn select_row(&mut self, row: usize) {
        self.change_selection(|viewport| viewport.set_pos(row));
        self.update_scroll();
    }

    /// Keep an edit attached to its row across every selection change.
    fn change_selection(&mut self, change: impl FnOnce(&mut Viewport)) {
        let previous = self.viewport.pos();
        change(&mut self.viewport);
        if self.viewport.pos() != previous {
            self.enter_browse();
        }
    }

    /// Navigate rows, exposing hidden continuation lines before leaving a row.
    ///
    /// Page movement repeats the same steps for the visible page height.
    /// Left and right remain available to the application's value editor.
    pub fn navigate(&mut self, action: NavAction) {
        let height = self.viewport.visible_rows();
        let steps = match action {
            NavAction::PageUp | NavAction::PageDown => height.saturating_sub(1).max(1),
            NavAction::HalfPageUp | NavAction::HalfPageDown => (height / 2).max(1),
            _ => 1,
        };
        for _ in 0..steps {
            match action {
                NavAction::Up | NavAction::PageUp | NavAction::HalfPageUp => self.up(),
                NavAction::Down | NavAction::PageDown | NavAction::HalfPageDown => self.down(),
                NavAction::Home => {
                    self.change_selection(Viewport::home);
                    self.viewport.set_scroll_offset(0);
                },
                NavAction::End => {
                    self.change_selection(Viewport::end);
                    self.viewport
                        .set_scroll_offset(self.line_targets.len().saturating_sub(height));
                },
                NavAction::Left | NavAction::Right => return,
            }
            self.update_scroll();
        }
    }

    fn up(&mut self) {
        let offset = self.viewport.scroll_offset();
        if self.viewport.visible_rows() > 0
            && let Some(lines) = self.row_lines.get(&self.viewport.pos())
            && lines.start < offset
        {
            self.viewport.set_scroll_offset(offset.saturating_sub(1));
        } else {
            self.change_selection(Viewport::up);
        }
    }

    fn down(&mut self) {
        let offset = self.viewport.scroll_offset();
        let height = self.viewport.visible_rows();
        if height > 0
            && let Some(lines) = self.row_lines.get(&self.viewport.pos())
            && lines.end > offset.saturating_add(height)
        {
            self.viewport.set_scroll_offset(offset.saturating_add(1));
        } else {
            self.change_selection(Viewport::down);
        }
    }

    /// Render generic settings rows and update the pane's line-target
    /// map for mouse hit testing.
    ///
    /// Use [`Self::render_lines`] to paint the lines after configuring the
    /// viewport geometry and scroll offset.
    #[must_use]
    pub fn render_rows(
        &mut self,
        rows: &[SettingsRow],
        options: SettingsRenderOptions<'_>,
    ) -> SettingsRender {
        let (max_label, selectable_count) = rows
            .iter()
            .filter(|row| matches!(row.identity, SettingsRowIdentity::Selectable(_)))
            .fold((0, 0), |(max_label, count), row| {
                (max_label.max(row.label.len()), count + 1)
            });
        self.set_row_count(selectable_count);
        let mut lines = Vec::new();
        let mut line_targets = Vec::new();
        let mut selection_index = 0;
        for row in rows {
            let SettingsRowIdentity::Selectable(target) = row.identity else {
                push_settings_header(&mut lines, &mut line_targets, &row.label, &options);
                continue;
            };
            let cursor = if self.viewport.pos() == selection_index {
                "▶ "
            } else {
                "  "
            };
            let selection = crate::selection_state(&self.viewport, selection_index, options.focus);
            let label = format!(
                "{}{cursor}{:<max_label$}  ",
                options.section_item_indent, row.label,
            );
            let context = SettingsLineContext {
                target,
                label: &label,
                selection,
                options: &options,
            };
            self.push_setting_row(&mut lines, &mut line_targets, &context, row);
            selection_index += 1;
        }
        self.set_line_targets(line_targets);
        SettingsRender {
            lines,
            selectable_count: selection_index,
        }
    }

    /// Draw settings lines using the configured viewport and record the
    /// displayed scroll offset for mouse hit testing.
    ///
    /// Call after setting the viewport's content area and scroll offset,
    /// either directly or through [`Self::update_scroll`]. Navigation can
    /// change the live offset afterward; clicks keep using this draw's offset
    /// until the next call paints the updated content.
    pub fn render_lines(&mut self, frame: &mut Frame, lines: Vec<Line<'_>>) {
        self.render_lines_at_width(frame, lines, self.viewport.content_area().width);
    }

    /// Limit paint width and keep the full viewport available for input.
    pub(crate) fn render_lines_at_width(
        &mut self,
        frame: &mut Frame,
        lines: Vec<Line<'_>>,
        width: u16,
    ) {
        let inner = self.viewport.content_area();
        let offset = self.viewport.scroll_offset();
        let visible_lines: Vec<_> = lines
            .into_iter()
            .skip(offset)
            .take(usize::from(inner.height))
            .collect();
        let paint_area = Rect {
            width: width.min(inner.width),
            ..inner
        };
        frame.render_widget(Paragraph::new(visible_lines), paint_area);
        self.drawn_scroll_offset = DrawnScrollOffset::Drawn(offset);
    }

    fn push_setting_row(
        &self,
        lines: &mut Vec<Line<'static>>,
        line_targets: &mut Vec<SettingsLineTarget>,
        context: &SettingsLineContext<'_>,
        row: &SettingsRow,
    ) {
        if let Some(error) = context.selected_inline_error(self) {
            push_wrapped_setting_value(
                lines,
                line_targets,
                context,
                error,
                patch_selection(
                    context.selection,
                    context.options,
                    context.options.inline_error_style,
                ),
                ValueOverflow::ElideWord,
            );
        } else if self.is_editing() && context.selection != PaneSelectionState::Unselected {
            let edited_text = render_editor_text(self.edited_text(), self.edit_cursor());
            push_wrapped_setting_value(
                lines,
                line_targets,
                context,
                &edited_text,
                patch_selection(context.selection, context.options, Style::default()),
                ValueOverflow::KeepEditorText,
            );
        } else {
            match row.kind {
                SettingsRowKind::Section => {},
                SettingsRowKind::Toggle | SettingsRowKind::Stepper => {
                    push_control_row(lines, line_targets, context, row);
                },
                SettingsRowKind::Value => {
                    let value_style = if row.value.starts_with("Not configured.") {
                        patch_selection(
                            context.selection,
                            context.options,
                            context.options.inline_error_style,
                        )
                    } else {
                        patch_selection(context.selection, context.options, Style::default())
                    };
                    let value = row.suffix.as_ref().map_or_else(
                        || row.value.clone(),
                        |suffix| format!("{}{suffix}", row.value),
                    );
                    push_wrapped_setting_value(
                        lines,
                        line_targets,
                        context,
                        &value,
                        value_style,
                        ValueOverflow::ElideWord,
                    );
                },
            }
        }
    }

    /// Consume one text-input key and return a command.
    pub fn handle_text_input(&mut self, bind: KeyBind) -> SettingsCommand {
        match bind.code {
            KeyCode::Enter => SettingsCommand::Save,
            KeyCode::Esc => SettingsCommand::Cancel,
            KeyCode::Left => {
                self.edit_cursor = prev_char_boundary(&self.edit_buffer, self.edit_cursor);
                SettingsCommand::None
            },
            KeyCode::Right => {
                self.edit_cursor = next_char_boundary(&self.edit_buffer, self.edit_cursor);
                SettingsCommand::None
            },
            KeyCode::Home => {
                self.edit_cursor = 0;
                SettingsCommand::None
            },
            KeyCode::End => {
                self.edit_cursor = self.edit_buffer.len();
                SettingsCommand::None
            },
            KeyCode::Backspace => {
                backspace_at_cursor(&mut self.edit_buffer, &mut self.edit_cursor);
                SettingsCommand::None
            },
            KeyCode::Delete => {
                delete_at_cursor(&mut self.edit_buffer, self.edit_cursor);
                SettingsCommand::None
            },
            KeyCode::Char(c) => {
                insert_char_at_cursor(&mut self.edit_buffer, &mut self.edit_cursor, c);
                SettingsCommand::None
            },
            _ => SettingsCommand::None,
        }
    }

    /// Current input mode for the overlay.
    ///
    /// - `EditState::Browse` → [`Mode::Navigable`].
    /// - `EditState::Editing` → [`Mode::TextInput`] with an inert handler. The input path calls
    ///   [`Self::handle_text_input`] directly and uses this mode only as a suppression signal for
    ///   global dispatch.
    #[must_use]
    pub fn mode<Ctx: AppContext>(&self, _: &Ctx) -> Mode<Ctx> {
        match self.edit_state {
            EditState::Editing => Mode::TextInput(settings_edit_keys::<Ctx>),
            EditState::Browse => Mode::Navigable,
        }
    }

    /// File path of the setting being edited, if any. Drives the
    /// framework's [`editor_target_path`](crate::Framework::editor_target_path)
    /// surface. Returns `None` outside `EditState::Editing`.
    #[must_use]
    pub fn editor_target(&self) -> Option<&Path> { self.editor_target.as_deref() }

    /// Bar slots for the overlay's local actions. The bar renderer
    /// consults this when [`Framework::overlay`](crate::Framework::overlay)
    /// is `Some(FrameworkOverlayId::Settings)`.
    #[must_use]
    pub fn bar_slots(&self) -> Vec<(BarRegion, BarSlot<OverlayAction>)> {
        OverlayAction::ALL
            .iter()
            .copied()
            .map(|action| (BarRegion::PaneAction, BarSlot::Single(action)))
            .collect()
    }
}

impl Default for SettingsPane {
    fn default() -> Self { Self::new() }
}

#[cfg(test)]
impl SettingsPane {
    /// Test-only constructor placing the pane in
    /// `EditState::Editing` with an optional editor target. Snapshot
    /// tests build this state directly so they can lock the bar output
    /// without driving the production `Browse → Editing` transition.
    pub(crate) fn for_test_editing(editor_target: Option<PathBuf>) -> Self {
        Self {
            edit_state: EditState::Editing,
            editor_target,
            viewport: Viewport::new(),
            drawn_scroll_offset: DrawnScrollOffset::Undrawn,
            line_targets: Vec::new(),
            row_lines: BTreeMap::new(),
            edit_buffer: String::new(),
            edit_cursor: 0,
            focus: crate::RenderFocus::inactive(),
        }
    }
}

/// Inert handler used only to mark settings editing as text-input
/// mode. The real mutation path is [`SettingsPane::handle_text_input`].
const fn settings_edit_keys<Ctx: AppContext>(_: KeyBind, _: &mut Ctx) {}

fn prev_char_boundary(s: &str, cursor: usize) -> usize {
    s[..cursor.min(s.len())]
        .char_indices()
        .next_back()
        .map_or(0, |(idx, _)| idx)
}

fn next_char_boundary(s: &str, cursor: usize) -> usize {
    s[cursor.min(s.len())..]
        .char_indices()
        .nth(1)
        .map_or(s.len(), |(idx, _)| cursor + idx)
}

fn backspace_at_cursor(buf: &mut String, cursor: &mut usize) {
    if *cursor == 0 {
        return;
    }
    let start = prev_char_boundary(buf, *cursor);
    buf.replace_range(start..*cursor, "");
    *cursor = start;
}

fn delete_at_cursor(buf: &mut String, cursor: usize) {
    if cursor >= buf.len() {
        return;
    }
    let end = next_char_boundary(buf, cursor);
    buf.replace_range(cursor..end, "");
}

fn insert_char_at_cursor(buf: &mut String, cursor: &mut usize, c: char) {
    buf.insert(*cursor, c);
    *cursor += c.len_utf8();
}

fn selection_overlay_style(
    selection: PaneSelectionState,
    options: &SettingsRenderOptions<'_>,
) -> Style {
    match selection {
        PaneSelectionState::Active => options.active_style,
        PaneSelectionState::Hovered => options.hovered_style,
        PaneSelectionState::Remembered => options.remembered_style,
        PaneSelectionState::Unselected => Style::default(),
    }
}

fn patch_selection(
    selection: PaneSelectionState,
    options: &SettingsRenderOptions<'_>,
    style: Style,
) -> Style {
    style.patch(selection_overlay_style(selection, options))
}

struct SettingsLineContext<'a> {
    target:    SettingsRowPayload,
    label:     &'a str,
    selection: PaneSelectionState,
    options:   &'a SettingsRenderOptions<'a>,
}

impl SettingsLineContext<'_> {
    fn selected_inline_error<'a>(&'a self, pane: &SettingsPane) -> Option<&'a str> {
        if self.selection != PaneSelectionState::Unselected && !pane.is_editing() {
            self.options.inline_error
        } else {
            None
        }
    }
}

fn push_settings_header(
    lines: &mut Vec<Line<'static>>,
    line_targets: &mut Vec<SettingsLineTarget>,
    name: &str,
    options: &SettingsRenderOptions<'_>,
) {
    lines.push(Line::from(vec![
        Span::raw(options.section_header_indent.to_string()),
        Span::styled(
            format!("{name}:"),
            options.title_style.add_modifier(Modifier::BOLD),
        ),
    ]));
    line_targets.push(SettingsLineTarget::Decoration);
}

fn push_control_row(
    lines: &mut Vec<Line<'static>>,
    line_targets: &mut Vec<SettingsLineTarget>,
    context: &SettingsLineContext<'_>,
    row: &SettingsRow,
) {
    let content_width = context.options.content_width;
    let label_style = patch_selection(
        context.selection,
        context.options,
        context.options.label_style,
    );
    let minimum_value_width = minimum_control_value_width(&row.value, content_width);
    let (start_marker, end_marker) = match content_width.saturating_sub(minimum_value_width) {
        4.. => ("< ", " >"),
        2..=3 => ("<", ">"),
        _ => ("", ""),
    };
    let marker_width = start_marker.len() + end_marker.len();
    let label_limit = content_width.saturating_sub(minimum_value_width + marker_width);
    let label_text = context.label.trim_end();
    // Use label padding first. Move the control only if the label and value cannot fit together.
    let label = if context.label.width() <= label_limit {
        context.label
    } else if label_text.width() < label_limit {
        wrap::split_at_cells(context.label, label_limit).0
    } else {
        let (visible_label, _) = wrap::split_at_cells(label_text, content_width);
        lines.push(Line::from(Span::styled(
            visible_label.to_owned(),
            label_style,
        )));
        line_targets.push(SettingsLineTarget::Row(context.target));
        ""
    };
    let label_width = label.width();
    let control_width = content_width.saturating_sub(label_width);
    let value_width = control_width.saturating_sub(marker_width);
    let marker_style = patch_selection(
        context.selection,
        context.options,
        context.options.muted_style,
    );
    let value_style = patch_selection(
        context.selection,
        context.options,
        control_style(row, context.options),
    );
    let continuation_prefix = " ".repeat(label_width + start_marker.len());
    let values = wrap_text_to_width(&row.value, value_width, ValueOverflow::ElideWord);
    let last = values.len() - 1;
    for (index, value) in values.into_iter().enumerate() {
        let mut spans = if index == 0 {
            vec![
                Span::styled(label.to_owned(), label_style),
                Span::styled(start_marker, marker_style),
            ]
        } else {
            vec![Span::styled(continuation_prefix.clone(), label_style)]
        };
        spans.push(Span::styled(value, value_style));
        if index == last {
            spans.push(Span::styled(end_marker, marker_style));
        }
        lines.push(Line::from(spans));
        line_targets.push(SettingsLineTarget::Row(context.target));
    }

    if let Some(suffix) = row
        .suffix
        .as_deref()
        .filter(|suffix| !suffix.trim().is_empty())
        && let Some(last_line) = lines.last_mut()
    {
        if last_line.width() + suffix.width() <= content_width {
            last_line
                .spans
                .push(Span::styled(suffix.to_owned(), label_style));
        } else {
            let prefix = " ".repeat(label_width);
            for chunk in wrap_text_to_width(suffix, control_width, ValueOverflow::ElideWord) {
                lines.push(Line::from(vec![
                    Span::styled(prefix.clone(), label_style),
                    Span::styled(chunk, label_style),
                ]));
                line_targets.push(SettingsLineTarget::Row(context.target));
            }
        }
    }
}

/// Reserve enough cells for each word or path component that can fit.
fn minimum_control_value_width(value: &str, content_width: usize) -> usize {
    value
        .split_whitespace()
        .map(|word| {
            let word_width = word.width();
            if word_width <= content_width {
                word_width
            } else {
                word.split(['/', '\\'])
                    .map(UnicodeWidthStr::width)
                    .filter(|width| *width <= content_width)
                    .max()
                    .unwrap_or(1)
            }
        })
        .max()
        .unwrap_or_default()
}

fn control_style(row: &SettingsRow, options: &SettingsRenderOptions<'_>) -> Style {
    match row.kind {
        SettingsRowKind::Toggle if row.value == "ON" => {
            options.success_style.add_modifier(Modifier::BOLD)
        },
        SettingsRowKind::Toggle => options.error_style.add_modifier(Modifier::BOLD),
        _ => Style::default(),
    }
}

fn push_wrapped_setting_value(
    lines: &mut Vec<Line<'static>>,
    line_targets: &mut Vec<SettingsLineTarget>,
    context: &SettingsLineContext<'_>,
    value: &str,
    value_style: Style,
    overflow: ValueOverflow,
) {
    let prefix_style = patch_selection(
        context.selection,
        context.options,
        context.options.label_style,
    );
    let prefix_width = context.label.width();
    let value_width = context.options.content_width.saturating_sub(prefix_width);
    let wrapped = wrap_text_to_width(value, value_width, overflow);
    let continuation_prefix = " ".repeat(prefix_width);

    for (index, chunk) in wrapped.into_iter().enumerate() {
        let visible_prefix = if index == 0 {
            context.label.to_owned()
        } else {
            continuation_prefix.clone()
        };
        lines.push(Line::from(vec![
            Span::styled(visible_prefix, prefix_style),
            Span::styled(chunk, value_style),
        ]));
        line_targets.push(SettingsLineTarget::Row(context.target));
    }
}

#[derive(Clone, Copy)]
enum ValueOverflow {
    /// Mark a word that exceeds the value column.
    ElideWord,
    /// Keep all text and the cursor in the editor.
    KeepEditorText,
}

/// Wrap each input line to the value column width.
fn wrap_text_to_width(value: &str, width: usize, overflow: ValueOverflow) -> Vec<String> {
    if width == 0 || value.trim().is_empty() {
        return vec![String::new()];
    }
    value
        .lines()
        .flat_map(|line| wrap_line_to_width(line, width, overflow))
        .collect()
}

/// Move whole words to the next line. Split long paths at their separators.
fn wrap_line_to_width(value: &str, width: usize, overflow: ValueOverflow) -> Vec<String> {
    let mut wrapped = Vec::new();
    let mut current = String::new();

    for word in value.split_whitespace() {
        let gap = usize::from(!current.is_empty());
        if current.width() + gap + word.width() <= width {
            if gap > 0 {
                current.push(' ');
            }
            current.push_str(word);
            continue;
        }

        if !current.is_empty() {
            wrapped.push(std::mem::take(&mut current));
        }

        if word.width() <= width {
            current = word.to_string();
            continue;
        }

        push_long_word(&mut wrapped, &mut current, word, width, overflow);
    }

    if !current.is_empty() {
        wrapped.push(current);
    }

    if wrapped.is_empty() {
        wrapped.push(String::new());
    }
    wrapped
}

fn push_long_word(
    wrapped: &mut Vec<String>,
    current: &mut String,
    word: &str,
    width: usize,
    overflow: ValueOverflow,
) {
    for part in word.split_inclusive(['/', '\\']) {
        if part.width() <= width {
            push_value_fragment(wrapped, current, part, width);
            continue;
        }
        match overflow {
            ValueOverflow::ElideWord => {
                let (component, separator) = if part.ends_with(['/', '\\']) {
                    part.split_at(part.len() - 1)
                } else {
                    (part, "")
                };
                let component = shorten_component(component, width);
                push_value_fragment(wrapped, current, &component, width);
                push_value_fragment(wrapped, current, separator, width);
            },
            ValueOverflow::KeepEditorText => {
                if !current.is_empty() {
                    wrapped.push(std::mem::take(current));
                }
                for grapheme in Span::raw(part).styled_graphemes(Style::default()) {
                    push_value_fragment(wrapped, current, grapheme.symbol, width);
                }
            },
        }
    }
}

/// Add a fragment at a path boundary or in the editor.
fn push_value_fragment(
    wrapped: &mut Vec<String>,
    current: &mut String,
    fragment: &str,
    width: usize,
) {
    if !current.is_empty() && current.width() + fragment.width() > width {
        wrapped.push(std::mem::take(current));
    }
    current.push_str(fragment);
}

/// Cut only a component that cannot fit on its own line.
fn shorten_component(component: &str, width: usize) -> String {
    if component.width() <= width {
        return component.to_owned();
    }
    let (prefix, _) = wrap::split_at_cells(component, width.saturating_sub(ELISION.width()));
    format!("{prefix}{ELISION}")
}

fn render_editor_text(buf: &str, cursor: usize) -> String {
    let mut rendered = String::with_capacity(buf.len() + 1);
    rendered.push_str(&buf[..cursor]);
    rendered.push('_');
    rendered.push_str(&buf[cursor..]);
    rendered
}

#[cfg(test)]
#[path = "settings_scroll_tests.rs"]
mod settings_scroll_tests;

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use crossterm::event::KeyCode;
    use ratatui::style::Color;
    use ratatui::style::Style;

    use super::SettingsLineTarget;
    use super::SettingsPane;
    use super::SettingsRenderOptions;
    use super::SettingsSelectionLine;
    use crate::AppContext;
    use crate::FocusedPane;
    use crate::Framework;
    use crate::KeyBind;
    use crate::KeyOutcome;
    use crate::Mode;
    use crate::PaneFocusState;
    use crate::SettingsRow;

    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    enum TestPaneId {
        Foo,
    }

    struct TestApp {
        framework: Framework<Self>,
    }

    impl AppContext for TestApp {
        type AppPaneId = TestPaneId;
        type ToastAction = Infallible;

        fn framework(&self) -> &Framework<Self> { &self.framework }
        fn framework_mut(&mut self) -> &mut Framework<Self> { &mut self.framework }
    }

    fn fresh_app() -> TestApp {
        TestApp {
            framework: Framework::new(FocusedPane::App(TestPaneId::Foo)),
        }
    }

    fn render_options() -> SettingsRenderOptions<'static> {
        SettingsRenderOptions {
            focus:                 PaneFocusState::Active,
            inline_error:          None,
            content_width:         24,
            section_header_indent: "",
            section_item_indent:   "",
            title_style:           Style::default().fg(Color::Blue),
            label_style:           Style::default(),
            muted_style:           Style::default(),
            success_style:         Style::default().fg(Color::Green),
            error_style:           Style::default().fg(Color::Red),
            inline_error_style:    Style::default().fg(Color::Red),
            active_style:          Style::default().bg(Color::DarkGray),
            remembered_style:      Style::default().bg(Color::Gray),
            hovered_style:         Style::default().bg(Color::Black),
        }
    }

    #[test]
    fn new_starts_in_browse_mode() {
        let pane = SettingsPane::new();
        let test_app = fresh_app();
        assert!(matches!(pane.mode(&test_app), Mode::Navigable));
    }

    #[test]
    fn editor_target_is_none_at_construction() {
        let pane = SettingsPane::new();
        assert!(pane.editor_target().is_none());
    }

    #[test]
    fn handle_key_always_returns_consumed() {
        let mut pane = SettingsPane::new();
        assert_eq!(pane.handle_key(&KeyBind::from('z')), KeyOutcome::Consumed,);
    }

    #[test]
    fn bar_slots_emit_one_slot_per_variant() {
        let pane = SettingsPane::new();
        let slots = pane.bar_slots();
        assert_eq!(slots.len(), 2);
    }

    #[test]
    fn enter_in_browse_transitions_to_editing() {
        let mut pane = SettingsPane::new();
        let test_app = fresh_app();
        let _ = pane.handle_key(&KeyCode::Enter.into());
        assert!(matches!(pane.mode(&test_app), Mode::TextInput(_)));
    }

    #[test]
    fn esc_in_editing_returns_to_browse() {
        let mut pane = SettingsPane::for_test_editing(None);
        let test_app = fresh_app();
        let _ = pane.handle_key(&KeyCode::Esc.into());
        assert!(matches!(pane.mode(&test_app), Mode::Navigable));
    }

    #[test]
    fn selecting_another_row_drops_an_edit_but_the_same_row_keeps_it() {
        let mut pane = SettingsPane::new();
        pane.set_row_count(2);
        pane.begin_editing("hana".to_string());
        pane.select_row(0);
        assert!(pane.is_editing());
        assert_eq!(pane.edit_buffer(), "hana");
        pane.select_row(1);
        assert!(!pane.is_editing());
        assert_eq!(pane.edit_buffer(), "");
    }

    #[test]
    fn begin_editing_sets_buffer_and_cursor() {
        let mut pane = SettingsPane::new();

        pane.begin_editing("hana".to_string());

        assert_eq!(pane.edit_buffer(), "hana");
        assert_eq!(pane.edit_cursor(), 4);
    }

    #[test]
    fn handle_text_input_mutates_owned_buffer() {
        let mut pane = SettingsPane::new();
        pane.begin_editing("ha".to_string());

        assert_eq!(
            pane.handle_text_input(KeyBind::from('n')),
            super::SettingsCommand::None
        );
        assert_eq!(
            pane.handle_text_input(KeyBind::from('a')),
            super::SettingsCommand::None
        );
        assert_eq!(pane.edit_buffer(), "hana");
        assert_eq!(pane.edit_cursor(), 4);

        let _ = pane.handle_text_input(KeyCode::Left.into());
        let _ = pane.handle_text_input(KeyCode::Backspace.into());

        assert_eq!(pane.edit_buffer(), "haa");
        assert_eq!(pane.edit_cursor(), 2);
    }

    #[test]
    fn handle_text_input_returns_save_and_cancel_commands() {
        let mut pane = SettingsPane::new();
        pane.begin_editing(String::new());

        assert_eq!(
            pane.handle_text_input(KeyCode::Enter.into()),
            super::SettingsCommand::Save
        );
        assert_eq!(
            pane.handle_text_input(KeyCode::Esc.into()),
            super::SettingsCommand::Cancel
        );
    }

    #[test]
    fn render_rows_wraps_continuations_at_value_column() {
        let mut pane = SettingsPane::new();
        let rows = vec![SettingsRow::value(
            0,
            "Projects",
            "alpha beta gamma delta epsilon",
        )];

        let settings_render = pane.render_rows(&rows, render_options());

        assert!(settings_render.lines.len() > 1);
        assert_eq!(pane.line_target(0), SettingsLineTarget::Row(0.into()));
        assert_eq!(pane.line_target(1), SettingsLineTarget::Row(0.into()));
        assert_eq!(
            settings_render.lines[0].spans[0].content.as_ref(),
            "▶ Projects  "
        );
        assert_eq!(
            settings_render.lines[1].spans[0].content.as_ref(),
            "            "
        );
    }

    /// A line break in a value starts a line of its own at the value
    /// column, however much room the line before it left.
    #[test]
    fn render_rows_starts_each_value_line_at_value_column() {
        let mut pane = SettingsPane::new();
        let rows = vec![SettingsRow::value(0, "Projects", "alpha\nbeta")];

        let settings_render = pane.render_rows(&rows, render_options());

        assert_eq!(settings_render.lines.len(), 2);
        assert_eq!(pane.line_target(1), SettingsLineTarget::Row(0.into()));
        assert_eq!(settings_render.lines[0].spans[1].content.as_ref(), "alpha");
        assert_eq!(
            settings_render.lines[1].spans[0].content.as_ref(),
            "            "
        );
        assert_eq!(settings_render.lines[1].spans[1].content.as_ref(), "beta");
    }

    #[test]
    fn render_rows_records_first_line_for_selection() {
        let mut pane = SettingsPane::new();
        let settings_rows = vec![
            SettingsRow::section("General"),
            SettingsRow::value(0, "Editor", "zed"),
        ];

        let settings_render = pane.render_rows(&settings_rows, render_options());

        assert_eq!(settings_render.selectable_count, 1);
        assert_eq!(
            pane.line_for_selection(0),
            SettingsSelectionLine::Rendered(1)
        );
    }

    #[test]
    fn render_rows_selected_toggle_inlines_suffix() {
        let mut pane = SettingsPane::new();
        let settings_rows = vec![
            SettingsRow::toggle(0, "Vim nav keys", true)
                .with_suffix("  maps h/j/k/l to arrow navigation"),
        ];

        let options = SettingsRenderOptions {
            content_width: 64,
            ..render_options()
        };
        let settings_render = pane.render_rows(&settings_rows, options);
        let line = settings_render.lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();

        assert!(line.contains("< ON >  maps h/j/k/l to arrow navigation"));
    }

    #[test]
    fn render_rows_editing_shows_cursor_in_buffer() {
        let mut pane = SettingsPane::new();
        pane.begin_editing("hana".to_string());
        pane.set_edit_buffer("hana".to_string(), 2);
        let rows = vec![SettingsRow::value(0, "Editor", "zed")];

        let settings_render = pane.render_rows(&rows, render_options());
        let line = settings_render.lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();

        assert!(line.contains("ha_na"));

        let word = "a".repeat(24);
        pane.set_edit_buffer(word.clone(), word.len());
        let rendered = pane.render_rows(&rows, render_options());
        let value: String = rendered
            .lines
            .iter()
            .map(|line| line.spans[1].content.as_ref())
            .collect();
        assert_eq!(value, format!("{word}_"));
    }
}
