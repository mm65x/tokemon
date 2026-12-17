use std::collections::HashMap;
use std::fmt::Write;

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::display::display_client;
use crate::render::{format_cost, format_tokens_short};
use crate::tui::app::App;
use crate::tui::hit::{block_top_title_area, rect_contains, surface_pill_hover_style, LineBuilder};
use crate::tui::theme;
use crate::types::{ModelUsage, Record};

/// Aggregated summary of a single provider for the interactive filter modal.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderOption {
    pub id: String,
    pub display_name: String,
    pub requests: u64,
    pub tokens: u64,
    pub cost_usd: f64,
}

/// Sortable column inside the provider filter modal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProviderSortColumn {
    Name,
    Requests,
    Tokens,
    #[default]
    Cost,
}

impl ProviderSortColumn {
    #[must_use]
    pub const fn default_desc(self) -> bool {
        !matches!(self, Self::Name)
    }
}

/// Interactive footer button targets inside the provider filter modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProviderFooterButton {
    ToggleAllNone,
    Close,
}

/// Pointer actions inside the provider filter modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseAction {
    HoverRow(Option<usize>),
    HoverHeader(Option<ProviderSortColumn>),
    HoverFooter(Option<ProviderFooterButton>),
    HoverClose(bool),
    SortBy(ProviderSortColumn),
    ToggleRow(usize),
    ToggleAllNone,
    ScrollUp,
    ScrollDown,
    Close,
}

/// Interactive cursor state for the provider filter modal.
#[derive(Debug, Clone)]
pub struct ProviderFilterState {
    pub selected: usize,
    pub scroll_offset: usize,
    pub sort_column: ProviderSortColumn,
    pub sort_desc: bool,
    pub hovered_row: Option<usize>,
    pub(crate) hovered_header: Option<ProviderSortColumn>,
    pub(crate) hovered_footer: Option<ProviderFooterButton>,
    pub hovered_close: bool,
}

impl Default for ProviderFilterState {
    fn default() -> Self {
        Self {
            selected: 0,
            scroll_offset: 0,
            sort_column: ProviderSortColumn::Cost,
            sort_desc: true,
            hovered_row: None,
            hovered_header: None,
            hovered_footer: None,
            hovered_close: false,
        }
    }
}

impl ProviderFilterState {
    pub fn ensure_selected_visible(&mut self, visible_rows: usize) {
        if visible_rows == 0 {
            return;
        }
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset.saturating_add(visible_rows) {
            self.scroll_offset = self.selected.saturating_add(1).saturating_sub(visible_rows);
        }
    }

    pub fn clear_hover(&mut self) {
        self.hovered_row = None;
        self.hovered_header = None;
        self.hovered_footer = None;
        self.hovered_close = false;
    }
}

/// Sort `options` in place by `col` and `desc`.
pub fn sort_provider_options(options: &mut [ProviderOption], col: ProviderSortColumn, desc: bool) {
    options.sort_by(|a, b| {
        let ord = match col {
            ProviderSortColumn::Name => a
                .display_name
                .to_lowercase()
                .cmp(&b.display_name.to_lowercase()),
            ProviderSortColumn::Requests => a.requests.cmp(&b.requests),
            ProviderSortColumn::Tokens => a.tokens.cmp(&b.tokens),
            ProviderSortColumn::Cost => a.cost_usd.total_cmp(&b.cost_usd),
        };
        let primary = if desc { ord.reverse() } else { ord };
        primary.then_with(|| a.id.cmp(&b.id))
    });
}

/// Build the sorted list of distinct providers discovered in `records`.
///
/// Sorted by cost descending, then total tokens descending, then provider ID ascending.
#[must_use]
pub fn build_provider_options(records: &[Record]) -> Vec<ProviderOption> {
    build_provider_options_with_history(records, &[], &[])
}

/// Build the sorted list of distinct providers from recent `records` plus historical
/// provider summaries (`historical_providers`, or `historical_models` fallback when
/// pre-computed provider stats are absent).
#[must_use]
pub fn build_provider_options_with_history(
    records: &[Record],
    historical_providers: &[ProviderOption],
    historical_models: &[ModelUsage],
) -> Vec<ProviderOption> {
    let mut map: HashMap<String, (u64, u64, f64)> = HashMap::new();
    for record in records {
        let entry = map
            .entry(record.provider.as_ref().to_string())
            .or_insert((0, 0, 0.0));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = entry.1.saturating_add(record.total_tokens());
        entry.2 += record.cost_usd.unwrap_or(0.0);
    }

    if historical_providers.is_empty() {
        for mu in historical_models {
            if mu.provider.is_empty() {
                continue;
            }
            let entry = map.entry(mu.provider.clone()).or_insert((0, 0, 0.0));
            entry.0 = entry.0.saturating_add(mu.request_count);
            entry.1 = entry.1.saturating_add(mu.total_tokens());
            entry.2 += mu.cost_usd;
        }
    } else {
        for hist in historical_providers {
            if hist.id.is_empty() {
                continue;
            }
            let entry = map.entry(hist.id.clone()).or_insert((0, 0, 0.0));
            entry.0 = entry.0.saturating_add(hist.requests);
            entry.1 = entry.1.saturating_add(hist.tokens);
            entry.2 += hist.cost_usd;
        }
    }

    let mut options: Vec<ProviderOption> = map
        .into_iter()
        .map(|(id, (requests, tokens, cost_usd))| ProviderOption {
            display_name: display_client(&id).into_owned(),
            id,
            requests,
            tokens,
            cost_usd,
        })
        .collect();

    options.sort_by(|a, b| {
        b.cost_usd
            .total_cmp(&a.cost_usd)
            .then_with(|| b.tokens.cmp(&a.tokens))
            .then_with(|| a.id.cmp(&b.id))
    });
    options
}

#[derive(Debug, Clone, Copy)]
struct ProviderModalLayout {
    popup: Rect,
    inner: Rect,
    header: Rect,
    body: Rect,
    footer: Rect,
    scroll_offset: usize,
    visible_rows: usize,
}

fn modal_layout(area: Rect, total: usize, state: &ProviderFilterState) -> ProviderModalLayout {
    let desired_height = u16::try_from(total.clamp(1, 16) + 6).unwrap_or(22);
    let popup_width = area.width.min(68).max(area.width.min(36));
    let popup_height = area.height.min(desired_height);

    let [popup_area] = Layout::horizontal([Constraint::Length(popup_width)])
        .flex(Flex::Center)
        .areas(
            Layout::vertical([Constraint::Length(popup_height)])
                .flex(Flex::Center)
                .areas::<1>(area)[0],
        );

    let inner = Rect::new(
        popup_area.x.saturating_add(1),
        popup_area.y.saturating_add(1),
        popup_area.width.saturating_sub(2),
        popup_area.height.saturating_sub(2),
    );
    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(inner);

    let visible_rows = usize::from(chunks[1].height);
    let max_scroll = total.saturating_sub(visible_rows);
    let scroll_offset = state.scroll_offset.min(max_scroll);

    ProviderModalLayout {
        popup: popup_area,
        inner,
        header: chunks[0],
        body: chunks[1],
        footer: chunks[2],
        scroll_offset,
        visible_rows,
    }
}

fn header_columns_layout(inner_w: usize, no_cost: bool) -> (usize, bool, bool) {
    let show_cost = !no_cost && inner_w >= 48;
    let show_reqs = inner_w >= 58;
    let metrics_width = usize::from(show_reqs) * 7 + 9 + usize::from(show_cost) * 11;
    let name_width = inner_w.saturating_sub(8 + metrics_width).max(8);
    (name_width, show_reqs, show_cost)
}

fn build_header_line(
    inner_w: usize,
    no_cost: bool,
    state: &ProviderFilterState,
) -> LineBuilder<ProviderSortColumn> {
    let (name_width, show_reqs, show_cost) = header_columns_layout(inner_w, no_cost);
    let style = Style::default()
        .fg(theme::cyan())
        .bg(theme::surface())
        .add_modifier(Modifier::BOLD);
    let hover = surface_pill_hover_style(style);
    let arrow_for = |col: ProviderSortColumn| -> &'static str {
        if state.sort_column == col {
            if state.sort_desc {
                " ▼"
            } else {
                " ▲"
            }
        } else {
            ""
        }
    };

    let mut b = LineBuilder::new();
    b.push_raw("      ", style);
    let raw_name = format!("Provider{}", arrow_for(ProviderSortColumn::Name));
    let name_clipped = if raw_name.chars().count() > name_width {
        truncate_label(&raw_name, name_width)
    } else {
        raw_name
    };
    let name_lbl = format!("{name_clipped:<name_width$}");
    b.push_action(name_lbl, style, hover, ProviderSortColumn::Name);

    if show_reqs {
        let reqs_lbl = format!(
            "{:>7}",
            format!("Reqs{}", arrow_for(ProviderSortColumn::Requests))
        );
        b.push_action(reqs_lbl, style, hover, ProviderSortColumn::Requests);
    }
    let tok_lbl = format!(
        "{:>9}",
        format!("Tokens{}", arrow_for(ProviderSortColumn::Tokens))
    );
    b.push_action(tok_lbl, style, hover, ProviderSortColumn::Tokens);

    if show_cost {
        let cost_lbl = format!(
            "{:>11}",
            format!("Cost{}", arrow_for(ProviderSortColumn::Cost))
        );
        b.push_action(cost_lbl, style, hover, ProviderSortColumn::Cost);
    }
    let trail = inner_w.saturating_sub(b.width());
    if trail > 0 {
        b.push_raw(" ".repeat(trail), style);
    }
    b
}

/// Number of visible provider rows in the modal body for `area` and `total` options.
#[must_use]
pub(crate) fn visible_rows_capacity(area: Rect, total: usize) -> usize {
    modal_layout(area, total, &ProviderFilterState::default()).visible_rows
}

fn build_close_control() -> LineBuilder<()> {
    let base = Style::default().fg(theme::dim()).bg(theme::surface());
    let hover = surface_pill_hover_style(base);
    let mut b = LineBuilder::new();
    b.push_raw(" ", base);
    b.push_action("[×]", base, hover, ());
    b.push_raw(" ", base);
    b
}

fn build_footer_line() -> LineBuilder<ProviderFooterButton> {
    let key = theme::status_key();
    let desc = theme::status_bar();
    let hover = surface_pill_hover_style(key);
    let mut b = LineBuilder::new();
    b.push_raw(" ", desc);
    b.push_raw("j/k", key);
    b.push_raw(" move  ", desc);
    b.push_raw("Space/Enter", key);
    b.push_raw(" toggle  ", desc);
    b.push_action(
        "a all/none",
        key,
        hover,
        ProviderFooterButton::ToggleAllNone,
    );
    b.push_raw("  ", desc);
    b.push_action("p/Esc close", key, hover, ProviderFooterButton::Close);
    b
}

/// Render the centered Providers Filter modal overlay.
#[allow(clippy::too_many_lines)]
pub fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let options = app.provider_options();
    let total = options.len();
    let enabled_count = options
        .iter()
        .filter(|opt| app.provider_enabled(&opt.id))
        .count();

    let state = &app.provider_filter_state;
    let layout = modal_layout(area, total, state);
    let popup_area = layout.popup;

    frame.render_widget(Clear, popup_area);

    let title = if app.has_provider_filter() {
        format!(" Providers Filter ({enabled_count}/{total}) ")
    } else {
        format!(" Providers Filter (all {total}) ")
    };

    let border_color = if app.has_provider_filter() {
        theme::yellow()
    } else {
        theme::accent()
    };

    let selected = state.selected.min(options.len().saturating_sub(1));
    let scroll_offset = layout.scroll_offset;

    let mut title_spans = vec![Span::styled(
        title,
        Style::default()
            .fg(theme::cyan())
            .bg(theme::surface())
            .add_modifier(Modifier::BOLD),
    )];
    if layout.visible_rows > 0 && total > layout.visible_rows {
        let first = scroll_offset + 1;
        let last = (scroll_offset + layout.visible_rows).min(total);
        title_spans.push(Span::styled(
            format!("({first}–{last}/{total}) "),
            Style::default().fg(theme::dim()).bg(theme::surface()),
        ));
    }

    let close_hovered = state.hovered_close.then_some(());
    let mut block = Block::default()
        .title(Line::from(title_spans))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color).bg(theme::surface()))
        .style(theme::card());
    if popup_area.width >= 20 {
        block = block
            .title_top(build_close_control().into_line(close_hovered.as_ref(), Alignment::Right));
    }

    let inner = block.inner(popup_area);
    frame.render_widget(block, popup_area);

    if inner.height < 3 || inner.width < 20 {
        return;
    }

    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(inner);

    let inner_w = usize::from(inner.width);
    let (name_width, show_reqs, show_cost) = header_columns_layout(inner_w, app.no_cost);

    // Interactive sortable column header
    let header_line = build_header_line(inner_w, app.no_cost, state)
        .into_line(state.hovered_header.as_ref(), Alignment::Left);
    frame.render_widget(Paragraph::new(header_line), chunks[0]);

    // Body rows
    let visible_rows = usize::from(chunks[1].height);
    if options.is_empty() {
        let empty = Paragraph::new(Line::from(Span::styled(
            "  No providers discovered in loaded records",
            theme::card_secondary(),
        )));
        frame.render_widget(empty, chunks[1]);
    } else {
        let mut lines: Vec<Line> = Vec::with_capacity(visible_rows);
        for (idx, opt) in options
            .iter()
            .enumerate()
            .skip(scroll_offset)
            .take(visible_rows)
        {
            let is_selected = idx == selected;
            let is_hovered = !is_selected && state.hovered_row == Some(idx);
            let is_enabled = app.provider_enabled(&opt.id);
            let checkbox = if is_enabled { "[x]" } else { "[ ]" };
            let name = truncate_label(&opt.display_name, name_width);

            let mut metrics = String::new();
            if show_reqs {
                let _ = write!(metrics, "{:>7}", format_tokens_short(opt.requests));
            }
            let _ = write!(metrics, "{:>9}", format_tokens_short(opt.tokens));
            if show_cost {
                metrics.push_str(&crate::render::helpers::pad_left_width(
                    &format_cost(opt.cost_usd),
                    11,
                ));
            }

            let bg = if is_selected {
                theme::accent_dim()
            } else if is_hovered {
                theme::surface_hover()
            } else {
                theme::surface()
            };
            let check_fg = if is_selected {
                if is_enabled {
                    theme::selection_edit_fg()
                } else {
                    theme::selection_fg()
                }
            } else if is_enabled {
                theme::green()
            } else {
                theme::dim()
            };
            let text_fg = if is_selected {
                theme::selection_fg()
            } else if is_hovered {
                theme::fg_bright()
            } else if is_enabled {
                theme::fg()
            } else {
                theme::dim()
            };
            let base = if is_selected || is_hovered {
                Style::default()
                    .fg(text_fg)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(text_fg).bg(bg)
            };
            let check_style = Style::default()
                .fg(check_fg)
                .bg(bg)
                .add_modifier(Modifier::BOLD);

            let used = 6 + name_width + crate::render::helpers::display_width(&metrics);
            let trail = inner_w.saturating_sub(used);

            lines.push(Line::from(vec![
                Span::styled("  ", base),
                Span::styled(checkbox, check_style),
                Span::styled(" ", base),
                Span::styled(format!("{name:<name_width$}"), base),
                Span::styled(metrics, base),
                Span::styled(" ".repeat(trail), base),
            ]));
        }
        frame.render_widget(Paragraph::new(lines), chunks[1]);
    }

    let footer = build_footer_line().into_line(state.hovered_footer.as_ref(), Alignment::Left);
    frame.render_widget(Paragraph::new(footer), chunks[2]);
}

/// Translate a pointer event into a provider filter modal action.
#[must_use]
pub(crate) fn mouse_action(area: Rect, app: &App, event: MouseEvent) -> Option<MouseAction> {
    if matches!(event.kind, MouseEventKind::Down(MouseButton::Right)) {
        return Some(MouseAction::Close);
    }
    let options = app.provider_options();
    let total = options.len();
    let layout = modal_layout(area, total, &app.provider_filter_state);

    if layout.popup.width >= 20
        && event.row == layout.popup.y
        && build_close_control()
            .hit_at(
                block_top_title_area(layout.popup),
                Alignment::Right,
                event.column,
                event.row,
            )
            .is_some()
    {
        return match event.kind {
            MouseEventKind::Moved => Some(MouseAction::HoverClose(true)),
            MouseEventKind::Down(MouseButton::Left) => Some(MouseAction::Close),
            _ => None,
        };
    }

    if layout.inner.height >= 3 && layout.inner.width >= 20 {
        if let Some(col) = build_header_line(
            usize::from(layout.inner.width),
            app.no_cost,
            &app.provider_filter_state,
        )
        .hit_at(layout.header, Alignment::Left, event.column, event.row)
        {
            return match event.kind {
                MouseEventKind::Moved => Some(MouseAction::HoverHeader(Some(col))),
                MouseEventKind::Down(MouseButton::Left) => Some(MouseAction::SortBy(col)),
                _ => None,
            };
        }

        if let Some(btn) =
            build_footer_line().hit_at(layout.footer, Alignment::Left, event.column, event.row)
        {
            return match event.kind {
                MouseEventKind::Moved => Some(MouseAction::HoverFooter(Some(btn))),
                MouseEventKind::Down(MouseButton::Left) => Some(match btn {
                    ProviderFooterButton::ToggleAllNone => MouseAction::ToggleAllNone,
                    ProviderFooterButton::Close => MouseAction::Close,
                }),
                _ => None,
            };
        }

        if rect_contains(layout.body, event.column, event.row) {
            let rel_row = usize::from(event.row.saturating_sub(layout.body.y));
            let row_idx = layout.scroll_offset.saturating_add(rel_row);
            return match event.kind {
                MouseEventKind::Moved => {
                    Some(MouseAction::HoverRow((row_idx < total).then_some(row_idx)))
                }
                MouseEventKind::Down(MouseButton::Left) if row_idx < total => {
                    Some(MouseAction::ToggleRow(row_idx))
                }
                MouseEventKind::ScrollUp => Some(MouseAction::ScrollUp),
                MouseEventKind::ScrollDown => Some(MouseAction::ScrollDown),
                _ => None,
            };
        }
    }

    if matches!(event.kind, MouseEventKind::Down(MouseButton::Left))
        && !rect_contains(layout.popup, event.column, event.row)
    {
        return Some(MouseAction::Close);
    }

    match event.kind {
        MouseEventKind::Moved => Some(MouseAction::HoverRow(None)),
        _ => None,
    }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::collections::BTreeSet;

    use chrono::Utc;
    use crossterm::event::KeyModifiers;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;
    use crate::config::Config;
    use crate::tui::app::Scope;
    use crate::tui::views::dashboard;

    fn make_record(provider: &'static str, tokens: u64, cost: f64) -> Record {
        Record {
            timestamp: Utc::now(),
            provider: Cow::Borrowed(provider),
            model: Some("claude-sonnet-4-6".to_string()),
            input_tokens: tokens,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: Some(cost),
            message_id: None,
            request_id: None,
            session_id: Some("s1".to_string()),
        }
    }

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        let area = buf.area;
        let mut out = String::new();
        for y in 0..area.height {
            for x in 0..area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn build_provider_options_sorts_by_cost_then_tokens_desc() {
        let records = vec![
            make_record("codex", 5_000, 1.0),
            make_record("claude-code", 2_000, 3.5),
            make_record("claude-code", 1_000, 1.5),
            make_record("gemini", 10_000, 1.0),
        ];
        let opts = build_provider_options(&records);
        assert_eq!(opts.len(), 3);
        assert_eq!(opts[0].id, "claude-code");
        assert_eq!(opts[0].display_name, "Claude Code");
        assert_eq!(opts[0].requests, 2);
        assert_eq!(opts[0].tokens, 3_000);
        assert!((opts[0].cost_usd - 5.0).abs() < 1e-9);
        // Same cost ($1.00): gemini has more tokens than codex
        assert_eq!(opts[1].id, "gemini");
        assert_eq!(opts[2].id, "codex");
    }

    #[test]
    fn provider_filter_modal_renders_checkboxes_metrics_and_badge() {
        let records = vec![
            make_record("claude-code", 1_500, 2.50),
            make_record("codex", 800, 1.00),
        ];
        let mut app = App::from_records_for_test(Config::default(), Scope::Today, records);
        app.disabled_providers = BTreeSet::from(["codex".to_string()]);
        app.show_provider_filter = true;

        let backend = TestBackend::new(100, 32);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| dashboard::render(frame, &app))
            .expect("render dashboard with provider filter modal");

        let rendered = buffer_text(&terminal);
        assert!(rendered.contains("Providers Filter (1/2)"), "{rendered}");
        assert!(rendered.contains("[x]"), "{rendered}");
        assert!(rendered.contains("[ ]"), "{rendered}");
        assert!(rendered.contains("Claude Code"), "{rendered}");
        assert!(rendered.contains("Codex CLI"), "{rendered}");
        assert!(rendered.contains("prov:1/2"), "{rendered}");
    }

    #[test]
    fn provider_filter_renders_scroll_indicator_when_providers_overflow() {
        let records: Vec<Record> = (1..=20)
            .map(|i| Record {
                timestamp: Utc::now(),
                provider: Cow::Owned(format!("prov-{i:02}")),
                model: Some("model-x".to_string()),
                input_tokens: 1_000,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_creation_1h_tokens: 0,
                thinking_tokens: 0,
                cost_usd: Some(f64::from(21 - i)),
                message_id: None,
                request_id: None,
                session_id: Some(format!("s-{i}")),
            })
            .collect();
        let mut app = App::from_records_for_test(Config::default(), Scope::Today, records);
        app.show_provider_filter = true;

        let backend = TestBackend::new(100, 32);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| dashboard::render(frame, &app))
            .expect("render overflowing provider modal");
        let rendered = buffer_text(&terminal);
        assert!(rendered.contains("1–18/20"), "{rendered}");

        app.provider_filter_state.selected = 19;
        app.provider_filter_state
            .ensure_selected_visible(visible_rows_capacity(Rect::new(0, 0, 100, 32), 20));
        terminal
            .draw(|frame| dashboard::render(frame, &app))
            .expect("render scrolled provider modal");
        let scrolled = buffer_text(&terminal);
        assert!(scrolled.contains("3–20/20"), "{scrolled}");
    }

    #[test]
    fn provider_filter_mouse_clicks_rows_footer_and_close_with_hover() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Today);
        app.show_provider_filter = true;
        let area = Rect::new(0, 0, 100, 30);
        let layout = modal_layout(
            area,
            app.provider_options().len(),
            &app.provider_filter_state,
        );

        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| render(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let top_row: String = (0..100)
            .map(|x| buf[(x, layout.popup.y)].symbol())
            .collect();
        let footer_row: String = (0..100)
            .map(|x| buf[(x, layout.footer.y)].symbol())
            .collect();

        let close_x =
            u16::try_from(top_row[..top_row.find("[×]").unwrap()].chars().count()).unwrap() + 1;
        let all_x = u16::try_from(
            footer_row[..footer_row.find("a all/none").unwrap()]
                .chars()
                .count(),
        )
        .unwrap()
            + 1;
        let done_x = u16::try_from(
            footer_row[..footer_row.find("p/Esc close").unwrap()]
                .chars()
                .count(),
        )
        .unwrap()
            + 1;

        let mv = |x, y| MouseEvent {
            kind: MouseEventKind::Moved,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        };
        let clk = |x, y| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            mouse_action(area, &app, mv(close_x, layout.popup.y)),
            Some(MouseAction::HoverClose(true))
        );
        assert_eq!(
            mouse_action(area, &app, clk(close_x, layout.popup.y)),
            Some(MouseAction::Close)
        );
        assert_eq!(
            mouse_action(area, &app, clk(all_x, layout.footer.y)),
            Some(MouseAction::ToggleAllNone)
        );
        assert_eq!(
            mouse_action(area, &app, clk(done_x, layout.footer.y)),
            Some(MouseAction::Close)
        );
        assert_eq!(
            mouse_action(area, &app, mv(layout.body.x + 3, layout.body.y)),
            Some(MouseAction::HoverRow(Some(0)))
        );
        assert_eq!(
            mouse_action(area, &app, clk(layout.body.x + 3, layout.body.y)),
            Some(MouseAction::ToggleRow(0))
        );
    }

    #[test]
    fn sortable_headers_outside_right_click_and_multibyte_currency_align() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut opts = build_provider_options(&[
            make_record("codex", 5_000, 1.0),
            make_record("claude-code", 2_000, 4.0),
            make_record("gemini", 9_000, 2.0),
        ]);
        sort_provider_options(&mut opts, ProviderSortColumn::Tokens, true);
        assert_eq!(opts[0].id, "gemini");
        sort_provider_options(&mut opts, ProviderSortColumn::Name, false);
        assert_eq!(opts[0].id, "claude-code");

        crate::currency::set_active_from_config(Some("EUR"), Some(0.9), true);
        let mut app = App::new_sample(&Config::default(), Scope::Month);
        app.show_provider_filter = true;
        let area = Rect::new(0, 0, 100, 30);
        let layout = modal_layout(
            area,
            app.provider_options().len(),
            &app.provider_filter_state,
        );
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| render(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let header_row: String = (0..100)
            .map(|x| buf[(x, layout.header.y)].symbol())
            .collect();
        let reqs_x = u16::try_from(
            header_row[..header_row.find("Reqs").unwrap()]
                .chars()
                .count(),
        )
        .unwrap()
            + 1;
        let cost_x = u16::try_from(
            header_row[..header_row.find("Cost").unwrap()]
                .chars()
                .count(),
        )
        .unwrap()
            + 1;

        let clk = |kind, column, row| MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            mouse_action(
                area,
                &app,
                clk(
                    MouseEventKind::Down(MouseButton::Left),
                    reqs_x,
                    layout.header.y
                ),
            ),
            Some(MouseAction::SortBy(ProviderSortColumn::Requests))
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                clk(MouseEventKind::Moved, cost_x, layout.header.y),
            ),
            Some(MouseAction::HoverHeader(Some(ProviderSortColumn::Cost)))
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                clk(MouseEventKind::Down(MouseButton::Left), 0, 0),
            ),
            Some(MouseAction::Close)
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                clk(
                    MouseEventKind::Down(MouseButton::Right),
                    layout.popup.x + 2,
                    layout.popup.y + 2,
                ),
            ),
            Some(MouseAction::Close)
        );
        for y in layout.body.y..layout.body.y + layout.body.height {
            assert_eq!(
                buf[(layout.popup.x + layout.popup.width - 1, y)].symbol(),
                "│"
            );
        }
        crate::currency::reset_to_usd();
    }
}
