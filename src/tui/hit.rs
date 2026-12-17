use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::theme;

/// A screen-space clickable/hoverable horizontal span produced from the same
/// segment list that renders a line widget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HitSpan<A> {
    pub rect: Rect,
    pub action: A,
}

/// One segment in a rendered line that optionally maps to an interactive action `A`.
#[derive(Debug, Clone)]
pub(crate) struct LineSegment<A> {
    pub text: String,
    pub style: Style,
    pub hover_style: Option<Style>,
    pub action: Option<A>,
}

/// Single-source-of-truth builder for horizontal lines with interactive segments.
///
/// Rendering calls `into_line(...)` and hit-testing calls `hit_spans(...)` on the
/// exact same `LineBuilder<A>`, guaranteeing pixel-exact alignment across left,
/// center, and right alignments and Unicode display widths.
#[derive(Debug, Clone)]
pub(crate) struct LineBuilder<A> {
    segments: Vec<LineSegment<A>>,
}

impl<A> Default for LineBuilder<A> {
    fn default() -> Self {
        Self {
            segments: Vec::new(),
        }
    }
}

impl<A> LineBuilder<A> {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_raw(&mut self, text: impl Into<String>, style: Style) {
        self.segments.push(LineSegment {
            text: text.into(),
            style,
            hover_style: None,
            action: None,
        });
    }

    pub fn push_action(
        &mut self,
        text: impl Into<String>,
        style: Style,
        hover_style: Style,
        action: A,
    ) {
        self.segments.push(LineSegment {
            text: text.into(),
            style,
            hover_style: Some(hover_style),
            action: Some(action),
        });
    }

    #[must_use]
    pub fn width(&self) -> usize {
        self.segments
            .iter()
            .map(|seg| Span::raw(seg.text.as_str()).width())
            .sum()
    }
}

impl<A: PartialEq + Clone> LineBuilder<A> {
    /// Convert this builder into a styled `ratatui::text::Line`, applying `hover_style`
    /// to any segment whose action equals `hovered`.
    #[must_use]
    pub fn into_line(self, hovered: Option<&A>, alignment: Alignment) -> Line<'static> {
        let spans: Vec<Span<'static>> = self
            .segments
            .into_iter()
            .map(|seg| {
                let is_hovered = match (&seg.action, hovered) {
                    (Some(action), Some(target)) => action == target,
                    _ => false,
                };
                let style = if is_hovered {
                    match seg.hover_style {
                        Some(hs) => hs,
                        None => default_hover_style(seg.style),
                    }
                } else {
                    seg.style
                };
                Span::styled(seg.text, style)
            })
            .collect();
        Line::from(spans).alignment(alignment)
    }

    /// Compute the exact screen `Rect` for each interactive segment when this line
    /// is rendered inside `area` with `alignment`.
    #[must_use]
    pub fn hit_spans(&self, area: Rect, alignment: Alignment) -> Vec<HitSpan<A>> {
        if area.width == 0 || area.height == 0 {
            return Vec::new();
        }
        let total_w = u16::try_from(self.width()).unwrap_or(u16::MAX);
        let fitted_w = total_w.min(area.width);
        let mut cursor = match alignment {
            Alignment::Left => area.x,
            Alignment::Right => area.x.saturating_add(area.width.saturating_sub(fitted_w)),
            Alignment::Center => area
                .x
                .saturating_add(area.width.saturating_sub(fitted_w) / 2),
        };
        let area_right = area.x.saturating_add(area.width);
        let mut hits = Vec::new();
        for seg in &self.segments {
            if cursor >= area_right {
                break;
            }
            let seg_w = u16::try_from(Span::raw(seg.text.as_str()).width()).unwrap_or(u16::MAX);
            let seg_end = cursor.saturating_add(seg_w).min(area_right);
            if seg_end > cursor {
                if let Some(ref action) = seg.action {
                    hits.push(HitSpan {
                        rect: Rect::new(cursor, area.y, seg_end - cursor, 1),
                        action: action.clone(),
                    });
                }
            }
            cursor = seg_end;
        }
        hits
    }

    /// Return the interactive action under `(col, row)`, if any.
    #[must_use]
    pub fn hit_at(&self, area: Rect, alignment: Alignment, col: u16, row: u16) -> Option<A> {
        if row != area.y {
            return None;
        }
        self.hit_spans(area, alignment)
            .into_iter()
            .find_map(|hit| rect_contains(hit.rect, col, row).then_some(hit.action))
    }
}

/// Return the top-border title inner region for a `Block::default().borders(Borders::ALL)`.
#[must_use]
pub(crate) const fn block_top_title_area(area: Rect) -> Rect {
    Rect::new(
        area.x.saturating_add(1),
        area.y,
        area.width.saturating_sub(2),
        1,
    )
}

/// Return `true` when `(column, row)` lies inside `area`.
#[must_use]
pub(crate) const fn rect_contains(area: Rect, column: u16, row: u16) -> bool {
    column >= area.x
        && column < area.x.saturating_add(area.width)
        && row >= area.y
        && row < area.y.saturating_add(area.height)
}

/// Default hover style for inline controls on the canvas background.
#[must_use]
pub(crate) fn default_hover_style(base: Style) -> Style {
    base.fg(theme::fg_bright())
        .bg(theme::surface_hover())
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
}

/// Hover style for inline pills on a surface background (modals and status bar).
#[must_use]
pub(crate) fn surface_pill_hover_style(base: Style) -> Style {
    base.fg(theme::selection_fg())
        .bg(theme::accent_dim())
        .add_modifier(Modifier::BOLD)
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::widgets::{Block, Borders};
    use ratatui::Terminal;

    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum TestBtn {
        First,
        Second,
    }

    #[test]
    fn hit_spans_align_with_rendered_left_and_right_block_titles() {
        let mut left = LineBuilder::new();
        left.push_raw(" ", Style::default());
        left.push_action("24×7", Style::default(), Style::default(), TestBtn::First);
        left.push_raw(" ", Style::default());

        let mut right = LineBuilder::new();
        right.push_raw(" ", Style::default());
        right.push_action("[↗]", Style::default(), Style::default(), TestBtn::Second);
        right.push_raw(" ", Style::default());

        let area = Rect::new(2, 3, 40, 5);
        let title_area = block_top_title_area(area);
        let left_hits = left.hit_spans(title_area, Alignment::Left);
        let right_hits = right.hit_spans(title_area, Alignment::Right);

        let mut terminal = Terminal::new(TestBackend::new(50, 10)).expect("terminal");
        terminal
            .draw(|f| {
                let block = Block::default()
                    .borders(Borders::ALL)
                    .title(left.clone().into_line(None, Alignment::Left))
                    .title_top(right.clone().into_line(None, Alignment::Right));
                f.render_widget(block, area);
            })
            .expect("draw");
        let buf = terminal.backend().buffer();

        let rendered_first: String = (left_hits[0].rect.x
            ..left_hits[0].rect.x + left_hits[0].rect.width)
            .map(|x| buf[(x, area.y)].symbol())
            .collect();
        assert_eq!(rendered_first, "24×7");

        let rendered_second: String = (right_hits[0].rect.x
            ..right_hits[0].rect.x + right_hits[0].rect.width)
            .map(|x| buf[(x, area.y)].symbol())
            .collect();
        assert_eq!(rendered_second, "[↗]");
    }
}
