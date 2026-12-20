//! Interactive modal for reordering, toggling, and stacking dashboard panes.

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::config::{default_bento_layout, normalized_bento_layout, BentoPaneSlot, PaneSpan};
use crate::tui::theme;

/// Interactive state backing the `:layout` / `L` Bento pane editor modal.
#[derive(Debug, Clone)]
pub struct LayoutEditorState {
    pub slots: Vec<BentoPaneSlot>,
    pub selected: usize,
    /// Snapshot captured when opening the modal so `Esc` reverts live previews cleanly.
    pub snapshot: Vec<BentoPaneSlot>,
    /// True when the user pressed `r` to revert back to the built-in responsive layout.
    pub reset_to_builtin: bool,
}

impl Default for LayoutEditorState {
    fn default() -> Self {
        Self {
            slots: default_bento_layout(),
            selected: 0,
            snapshot: Vec::new(),
            reset_to_builtin: false,
        }
    }
}

impl LayoutEditorState {
    #[must_use]
    pub fn open_from(current: &[BentoPaneSlot]) -> Self {
        Self {
            slots: normalized_bento_layout(current),
            selected: 0,
            snapshot: current.to_vec(),
            reset_to_builtin: false,
        }
    }

    pub fn move_cursor(&mut self, delta: isize) {
        if self.slots.is_empty() {
            self.selected = 0;
            return;
        }
        let len = self.slots.len();
        let next = if delta < 0 {
            self.selected.saturating_sub(delta.unsigned_abs())
        } else {
            self.selected
                .saturating_add(delta.unsigned_abs())
                .min(len - 1)
        };
        self.selected = next;
    }

    pub fn reorder_selected(&mut self, up: bool) -> bool {
        if up {
            if self.selected == 0 || self.selected >= self.slots.len() {
                return false;
            }
            self.slots.swap(self.selected, self.selected - 1);
            self.selected -= 1;
        } else {
            if self.selected + 1 >= self.slots.len() {
                return false;
            }
            self.slots.swap(self.selected, self.selected + 1);
            self.selected += 1;
        }
        self.reset_to_builtin = false;
        true
    }

    pub fn toggle_selected_visible(&mut self) -> bool {
        let Some(slot) = self.slots.get_mut(self.selected) else {
            return false;
        };
        slot.visible = !slot.visible;
        self.reset_to_builtin = false;
        true
    }

    pub fn cycle_selected_span(&mut self, forward: bool) -> bool {
        let Some(slot) = self.slots.get_mut(self.selected) else {
            return false;
        };
        slot.span = if forward {
            slot.span.next()
        } else {
            slot.span.prev()
        };
        self.reset_to_builtin = false;
        true
    }

    pub fn stack_all_full(&mut self) {
        for slot in &mut self.slots {
            slot.span = PaneSpan::Full;
        }
        self.reset_to_builtin = false;
    }

    pub fn reset_default(&mut self) {
        self.slots = default_bento_layout();
        self.selected = 0;
        self.reset_to_builtin = true;
    }

    /// Return the layout to persist/preview (`Vec::new()` signals built-in responsive layout).
    #[must_use]
    pub fn effective_layout(&self) -> Vec<BentoPaneSlot> {
        if self.reset_to_builtin {
            Vec::new()
        } else {
            self.slots.clone()
        }
    }
}

/// Click target inside the Layout Editor modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutEditorClick {
    Row(usize),
    ToggleVisible(usize),
    CycleSpan(usize),
    MoveUp(usize),
    MoveDown(usize),
    Close,
    Outside,
}

fn popup_rect(area: Rect, slot_count: usize) -> Rect {
    let w = area.width.saturating_sub(4).clamp(44, 72);
    let wanted_h = u16::try_from(slot_count).unwrap_or(8).saturating_add(7);
    let h = area.height.saturating_sub(2).min(wanted_h).max(10);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

#[allow(clippy::too_many_lines)]
pub fn render(frame: &mut Frame, state: &LayoutEditorState) {
    let area = frame.area();
    let popup = popup_rect(area, state.slots.len());
    frame.render_widget(Clear, popup);

    let title_right = Line::from(vec![
        Span::styled(
            " [×] ",
            Style::default()
                .fg(theme::dim())
                .bg(theme::surface())
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
    ]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent()))
        .style(Style::default().bg(theme::surface()))
        .title(Line::from(vec![Span::styled(
            " Bento Layout Editor ",
            Style::default()
                .fg(theme::fg_bright())
                .bg(theme::surface())
                .add_modifier(Modifier::BOLD),
        )]))
        .title_top(title_right.alignment(Alignment::Right));

    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height < 4 || inner.width < 30 {
        return;
    }

    let mut lines: Vec<Line> = Vec::with_capacity(state.slots.len() + 4);
    lines.push(Line::from(vec![Span::styled(
        " Order · Visibility · Width (Full = always stack vertically)",
        Style::default().fg(theme::dim()).bg(theme::surface()),
    )]));
    lines.push(Line::from(""));

    let row_w = usize::from(inner.width);
    for (idx, slot) in state.slots.iter().enumerate() {
        let is_sel = idx == state.selected;
        let bg = if is_sel {
            theme::surface_hover()
        } else {
            theme::surface()
        };
        let fg = if is_sel {
            theme::fg_bright()
        } else if slot.visible {
            theme::fg()
        } else {
            theme::dim()
        };
        let vis_text = if slot.visible { "[x]" } else { "[ ]" };
        let vis_color = if slot.visible {
            theme::green()
        } else {
            theme::dim()
        };
        let span_text = format!("[{:^4}]", slot.span.label());
        let span_color = match slot.span {
            PaneSpan::Full => theme::accent(),
            PaneSpan::Half => theme::cyan(),
            PaneSpan::Auto => theme::dim(),
        };
        let marker = if is_sel { "▸ " } else { "  " };
        let label = format!("{:<18}", slot.pane.label());
        let controls = " ↑ ↓ ";
        let fixed_w = 2 + 3 + 1 + 18 + 1 + 6 + 1 + 5;
        let desc_room = row_w.saturating_sub(fixed_w + 1);
        let desc = if desc_room >= 12 {
            let raw = slot.pane.description();
            let clipped: String = raw.chars().take(desc_room).collect();
            format!(" {clipped:<desc_room$}")
        } else {
            " ".repeat(row_w.saturating_sub(fixed_w))
        };
        lines.push(Line::from(vec![
            Span::styled(
                marker,
                Style::default()
                    .fg(theme::accent())
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                vis_text,
                Style::default()
                    .fg(vis_color)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ", Style::default().bg(bg)),
            Span::styled(
                label,
                Style::default().fg(fg).bg(bg).add_modifier(if is_sel {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
            ),
            Span::styled(" ", Style::default().bg(bg)),
            Span::styled(
                span_text,
                Style::default()
                    .fg(span_color)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(desc, Style::default().fg(theme::dim()).bg(bg)),
            Span::styled(controls, Style::default().fg(theme::fg_bright()).bg(bg)),
        ]));
    }

    lines.push(Line::from(""));
    let footer = if state.reset_to_builtin {
        " Built-in default queued · Enter save · Esc cancel"
    } else {
        " j/k select · J/K move · Space show · ←/→ span · s stack · r reset · Enter save"
    };
    lines.push(Line::from(Span::styled(
        footer,
        Style::default().fg(theme::dim()).bg(theme::surface()),
    )));
    frame.render_widget(Paragraph::new(lines), inner);
}

#[must_use]
pub fn hit_test(area: Rect, state: &LayoutEditorState, col: u16, row: u16) -> LayoutEditorClick {
    let popup = popup_rect(area, state.slots.len());
    if col < popup.x
        || col >= popup.x + popup.width
        || row < popup.y
        || row >= popup.y + popup.height
    {
        return LayoutEditorClick::Outside;
    }
    if row == popup.y && col >= popup.x + popup.width.saturating_sub(7) {
        return LayoutEditorClick::Close;
    }
    let inner = Block::default().borders(Borders::ALL).inner(popup);
    let rows_start_y = inner.y.saturating_add(2);
    if row >= rows_start_y {
        let idx = usize::from(row - rows_start_y);
        if idx < state.slots.len() && col >= inner.x && col < inner.x + inner.width {
            let rel_x = col - inner.x;
            let right_edge = inner.width;
            if (2..5).contains(&rel_x) {
                return LayoutEditorClick::ToggleVisible(idx);
            }
            if (24..30).contains(&rel_x) {
                return LayoutEditorClick::CycleSpan(idx);
            }
            if rel_x >= right_edge.saturating_sub(5) && rel_x < right_edge.saturating_sub(2) {
                return LayoutEditorClick::MoveUp(idx);
            }
            if rel_x >= right_edge.saturating_sub(2) {
                return LayoutEditorClick::MoveDown(idx);
            }
            return LayoutEditorClick::Row(idx);
        }
    }
    LayoutEditorClick::Row(state.selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_editor_reorders_toggles_cycles_span_stacks_and_resets() {
        let mut st = LayoutEditorState::open_from(&[]);
        assert_eq!(st.slots.len(), 8);
        st.move_cursor(3); // Quota
        assert_eq!(st.slots[st.selected].pane, crate::config::BentoPane::Quota);
        assert!(st.reorder_selected(true));
        assert_eq!(st.slots[2].pane, crate::config::BentoPane::Quota);
        assert!(st.cycle_selected_span(true));
        assert_eq!(st.slots[2].span, PaneSpan::Full);
        assert!(st.toggle_selected_visible());
        assert!(!st.slots[2].visible);
        st.stack_all_full();
        assert!(st.slots.iter().all(|s| s.span == PaneSpan::Full));
        st.reset_default();
        assert!(st.effective_layout().is_empty());
    }
}
