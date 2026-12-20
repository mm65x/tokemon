use chrono::NaiveDate;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState};
use ratatui::Frame;

use crate::config::ColumnConfig;
use crate::display;
use crate::render::helpers::cache_hit_pct;
use crate::render::{format_cache_hit, format_cost, format_tokens_short, CostScale};
use crate::tui::app::{
    compute_cost_delta_pct, compute_tokens_delta_pct, model_compare_key, App, HoverTarget,
};
use crate::tui::diff::RowKey;
use crate::tui::hit::{block_top_title_area, default_hover_style, rect_contains, LineBuilder};
use crate::tui::theme;
use crate::types::GroupBy;

/// Clickable view tabs rendered on the top-right border of the usage table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableTab {
    Models,
    History,
    Sessions,
    Profile,
}

/// Clickable bottom-border actions on the usage table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BottomAction {
    CycleGroupBy,
    ToggleHistoryFoldAll,
}

/// Clickable / sortable table column identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SortColumn {
    Name,
    Date,
    Api,
    Client,
    Requests,
    Input,
    Output,
    CacheRead,
    CacheWrite,
    CacheHit,
    Thinking,
    Total,
    Share,
    AvgPerReq,
    Cost,
    Delta,
}

impl SortColumn {
    #[must_use]
    pub(crate) const fn default_descending(self) -> bool {
        !matches!(self, Self::Name | Self::Api | Self::Client)
    }

    #[must_use]
    pub(crate) const fn is_numeric(self) -> bool {
        !matches!(self, Self::Name | Self::Date | Self::Api | Self::Client)
    }

    #[must_use]
    pub(crate) const fn label_for(self, no_cost: bool) -> &'static str {
        match self {
            Self::Name => "Model",
            Self::Date => "Date",
            Self::Api => "API",
            Self::Client => "Client",
            Self::Requests => "Reqs",
            Self::Input => "Input",
            Self::Output => "Output",
            Self::CacheRead => "C.Read",
            Self::CacheWrite => "C.Write",
            Self::CacheHit => "Cache%",
            Self::Thinking => "Think",
            Self::Total => "Total",
            Self::Share => "Share",
            Self::AvgPerReq => {
                if no_cost {
                    "Tok/r"
                } else {
                    "$/req"
                }
            }
            Self::Cost => "Cost",
            Self::Delta => "Δ%",
        }
    }

    #[must_use]
    pub(crate) const fn short_label(self, no_cost: bool) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Date => "date",
            Self::Api => "api",
            Self::Client => "client",
            Self::Requests => "reqs",
            Self::Input => "in",
            Self::Output => "out",
            Self::CacheRead => "c.read",
            Self::CacheWrite => "c.write",
            Self::CacheHit => "cache%",
            Self::Thinking => "think",
            Self::Total => "tokens",
            Self::Share => "share",
            Self::AvgPerReq => {
                if no_cost {
                    "tok/r"
                } else {
                    "$/req"
                }
            }
            Self::Cost => "cost",
            Self::Delta => "Δ%",
        }
    }
}

/// Active detail-table presentation mode used to tailor columns and headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableViewMode {
    Models(GroupBy),
    History(GroupBy),
    Sessions,
}

/// Context governing view-tailored column visibility and formatting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TableColumnContext {
    pub view: TableViewMode,
    pub no_cost: bool,
    pub show_delta: bool,
    pub has_cache: bool,
    pub has_thinking: bool,
    pub has_requests: bool,
}

impl TableColumnContext {
    #[must_use]
    pub(crate) fn from_app(app: &App) -> Self {
        let view = if app.show_sessions {
            TableViewMode::Sessions
        } else if app.show_history {
            TableViewMode::History(app.group_by)
        } else {
            TableViewMode::Models(app.group_by)
        };
        let show_delta = app.show_compare
            && !app.show_sessions
            && !app.show_history
            && app.drill_period.is_none()
            && app.drill_target.is_none()
            && app.detail_prev_total_cost.is_some();
        Self {
            view,
            no_cost: app.no_cost,
            show_delta,
            has_cache: app
                .detail_total_cache_read
                .saturating_add(app.detail_total_cache_write)
                > 0,
            has_thinking: app.detail_total_thinking > 0,
            has_requests: app.detail_total_requests > 0,
        }
    }

    #[cfg(test)]
    #[must_use]
    const fn for_test(view: TableViewMode, show_delta: bool) -> Self {
        Self {
            view,
            no_cost: false,
            show_delta,
            has_cache: true,
            has_thinking: true,
            has_requests: true,
        }
    }

    #[must_use]
    const fn col0_label(self) -> &'static str {
        match self.view {
            TableViewMode::Models(GroupBy::Client) => "Client",
            TableViewMode::Models(_) => "Model",
            TableViewMode::History(_) => "Period",
            TableViewMode::Sessions => "Session",
        }
    }

    #[must_use]
    const fn allow_api(self) -> bool {
        !matches!(
            self.view,
            TableViewMode::Models(GroupBy::Client) | TableViewMode::History(GroupBy::Client)
        )
    }

    #[must_use]
    const fn allow_client(self) -> bool {
        matches!(
            self.view,
            TableViewMode::Models(GroupBy::ModelClient)
                | TableViewMode::History(GroupBy::ModelClient)
                | TableViewMode::Sessions
        )
    }

    #[must_use]
    const fn allow_date(self) -> bool {
        matches!(self.view, TableViewMode::Sessions)
    }
}

const MIN_WIDTH_FOR_VIEW_TABS: u16 = 54;
const MIN_WIDTH_FOR_PROFILE_TAB: u16 = 70;
const MIN_WIDTH_FOR_BACK_BUTTON: u16 = 34;
const MIN_WIDTH_FOR_GROUP_PILL: u16 = 38;
const MIN_WIDTH_FOR_FOLD_PILL: u16 = 58;
const SHARE_WIDTH_COMPACT: usize = 10;
const SHARE_WIDTH_WIDE: usize = 15;
const MAX_API_COL_WIDTH: usize = 12;
const MAX_CLIENT_COL_WIDTH: usize = 16;

/// Number of scrollable body rows inside `area` (excluding borders, header row,
/// and the pinned `TOTAL` footer row).
#[must_use]
pub(crate) const fn body_rows_capacity(area: Rect) -> u16 {
    let inner_h = area.height.saturating_sub(2);
    if inner_h < 3 {
        0
    } else {
        inner_h.saturating_sub(2)
    }
}

/// Return which token classes are folded into `Input` / `Output` at the current
/// terminal geometry: `(fold_cache_read, fold_cache_write, fold_thinking)`.
#[must_use]
pub(crate) fn active_folding(area: Rect, app: &App) -> (bool, bool, bool) {
    let layout_table = if area.width == 0 || area.height == 0 {
        Rect::new(0, 0, 120, 30)
    } else {
        crate::tui::views::dashboard::dashboard_layout_for_app(area, app).usage_table
    };
    let inner_w = usize::from(layout_table.width.saturating_sub(2)).max(20);
    let ctx = TableColumnContext::from_app(app);
    let cols =
        choose_columns_for_context(inner_w, app.cached_column_widths, &app.config.columns, ctx);
    (
        !cols.show_cache_read,
        !cols.show_cache_write,
        !cols.show_thinking,
    )
}

/// Format a compact session label with middle-elided ID and dominant model.
#[must_use]
pub(crate) fn format_session_label(session_id: &str, dominant_model: &str) -> String {
    let short_id = elide_middle(session_id, 13);
    format!("{short_id} · {dominant_model}")
}

/// Render the main usage detail table without an inline profile toggle pill.
#[cfg_attr(not(test), allow(dead_code))]
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    render_with_profile_tab(frame, area, app, None);
}

fn render_empty_table_state(frame: &mut Frame, inner: Rect, app: &App) {
    let msg = if app.all_providers_disabled() {
        "All providers disabled — press p to enable".to_string()
    } else if !app.applied_filter.is_empty() {
        if app.show_sessions {
            format!("No sessions matching \"{}\"", app.applied_filter)
        } else if app.show_history {
            format!("No history matching \"{}\"", app.applied_filter)
        } else {
            format!("No models matching \"{}\"", app.applied_filter)
        }
    } else if let Some(ref api) = app.api_filter {
        format!("No usage for API `{api}` in this scope (Esc to clear)")
    } else if !app.disabled_providers.is_empty() {
        "No usage for enabled clients in this scope (press p to adjust)".to_string()
    } else if app.show_sessions {
        "No sessions found for this period".to_string()
    } else {
        "No usage data found for this period".to_string()
    };
    let paragraph = Paragraph::new(Line::from(Span::styled(msg, theme::text_dim())))
        .alignment(Alignment::Center);
    let centered_area = Rect::new(inner.x, inner.y + inner.height / 2, inner.width, 1);
    frame.render_widget(paragraph, centered_area);
}

fn build_table_header(cols: ColumnSet, app: &App) -> Row<'static> {
    let hovered_col = match app.hovered {
        Some(HoverTarget::TableColumn(col)) => Some(col),
        _ => None,
    };
    let header_cells: Vec<Cell> = cols
        .columns()
        .into_iter()
        .map(|(col, label)| {
            let is_sorted = app.sort_column == col;
            let is_hovered = hovered_col == Some(col);
            let text = if is_sorted {
                let arrow = if app.sort_descending { "▼" } else { "▲" };
                format!("{label}{arrow}")
            } else {
                label.to_string()
            };
            let mut style = theme::header();
            if is_sorted {
                style = style.fg(theme::accent()).add_modifier(Modifier::BOLD);
            }
            if is_hovered {
                style = style
                    .fg(theme::fg_bright())
                    .bg(theme::surface_hover())
                    .add_modifier(Modifier::UNDERLINED);
            }
            let line = if col.is_numeric() {
                Line::from(Span::styled(text, style)).right_aligned()
            } else {
                Line::from(Span::styled(text, style))
            };
            Cell::from(line)
        })
        .collect();
    Row::new(header_cells).height(1)
}

/// Render the main usage detail table, optionally showing a clickable `[Profile]` toggle pill
/// (`Some(true)` = inline profile currently visible, `Some(false)` = available but hidden).
#[allow(clippy::too_many_lines)]
pub(crate) fn render_with_profile_tab(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    profile_tab: Option<bool>,
) {
    let data_row_count = app.selectable_row_count();
    let body_height = usize::from(body_rows_capacity(area));
    let offset = usize::from(app.scroll_offset).min(data_row_count.saturating_sub(1));
    let visible_end = offset.saturating_add(body_height).min(data_row_count);

    let table_focused = app.focused_pane == Some(crate::config::BentoPane::UsageTable);
    let border_style = if table_focused {
        Style::default()
            .fg(theme::accent())
            .bg(theme::bg())
            .add_modifier(Modifier::BOLD)
    } else {
        theme::border()
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(border_style)
        .style(theme::text());

    block = apply_top_titles(block, area, app, profile_tab);
    block = apply_bottom_titles(
        block,
        area,
        app,
        data_row_count,
        body_height,
        offset,
        visible_end,
    );

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 3 || inner.width < 20 {
        return;
    }

    if is_table_empty(app) {
        render_empty_table_state(frame, inner, app);
        return;
    }

    let ctx = TableColumnContext::from_app(app);
    let cols = choose_columns_for_context(
        usize::from(inner.width),
        app.cached_column_widths,
        &app.config.columns,
        ctx,
    );
    let spacing = cols.effective_spacing(usize::from(inner.width));
    let share_width = cols.effective_share_width(usize::from(inner.width));
    let widths = cols.widths_for_area(usize::from(inner.width));
    let col0_width = usize::from(
        Layout::horizontal(widths.clone())
            .spacing(u16::try_from(spacing).unwrap_or(1))
            .split(Rect::new(inner.x, inner.y, inner.width, 1))
            .first()
            .map_or(inner.width, |r| r.width),
    );
    let header = build_table_header(cols, app);

    let visible_selected = app
        .selected_row
        .filter(|&idx| idx < data_row_count)
        .and_then(|idx| idx.checked_sub(offset))
        .filter(|&rel| offset + rel < visible_end);

    let visible_specs = build_visible_row_specs(app, offset, visible_end, visible_selected, cols);
    let rows = build_rendered_rows(
        &visible_specs,
        cols,
        &app.applied_filter,
        col0_width,
        share_width,
    );

    let table_rows_shown = visible_specs.len();
    let table_height =
        u16::try_from(1usize.saturating_add(table_rows_shown)).unwrap_or(inner.height);
    let upper_area = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        table_height.min(inner.height),
    );

    let select_style = Style::default()
        .bg(theme::accent_dim())
        .fg(theme::selection_fg())
        .add_modifier(Modifier::BOLD);
    let table = Table::new(rows, widths.clone())
        .column_spacing(u16::try_from(spacing).unwrap_or(1))
        .header(header)
        .row_highlight_style(select_style);

    let mut table_state = TableState::default()
        .with_offset(0)
        .with_selected(visible_selected);
    frame.render_stateful_widget(table, upper_area, &mut table_state);

    render_pinned_footer_and_scrollbar(
        frame,
        area,
        inner,
        app,
        cols,
        &widths,
        spacing,
        data_row_count,
        body_height,
        table_rows_shown,
        offset,
    );
}

fn build_rendered_rows(
    specs: &[TableRowSpec],
    cols: ColumnSet,
    applied_filter: &str,
    col0_width: usize,
    share_width: usize,
) -> Vec<Row<'static>> {
    specs
        .iter()
        .map(|spec| {
            let row =
                Row::new(spec.to_cells(cols, applied_filter, col0_width, share_width)).height(1);
            if spec.is_selected {
                row.style(
                    Style::default()
                        .bg(theme::accent_dim())
                        .fg(theme::selection_fg())
                        .add_modifier(Modifier::BOLD),
                )
            } else if spec.is_hovered {
                row.style(Style::default().bg(theme::surface_hover()))
            } else {
                row
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn render_pinned_footer_and_scrollbar(
    frame: &mut Frame,
    area: Rect,
    inner: Rect,
    app: &App,
    cols: ColumnSet,
    widths: &[Constraint],
    spacing: usize,
    data_row_count: usize,
    body_height: usize,
    table_rows_shown: usize,
    offset: usize,
) {
    // Draw divider rule + pinned TOTAL footer row directly below short tables or anchored at bottom.
    let spare_after_rows = body_height.saturating_sub(table_rows_shown);
    let total_y = if data_row_count <= body_height && spare_after_rows >= 1 {
        let rule_y = inner.y + 1 + u16::try_from(table_rows_shown).unwrap_or(0);
        if rule_y < inner.y + inner.height.saturating_sub(1) {
            let rule = "─".repeat(usize::from(inner.width));
            frame.render_widget(
                Line::from(Span::styled(
                    rule,
                    Style::default().fg(theme::border_color()).bg(theme::bg()),
                )),
                Rect::new(inner.x, rule_y, inner.width, 1),
            );
            rule_y + 1
        } else {
            inner.y + inner.height - 1
        }
    } else {
        inner.y + inner.height - 1
    };

    render_pinned_total_row(
        frame,
        Rect::new(inner.x, total_y, inner.width, 1),
        app,
        cols,
        widths,
        spacing,
    );

    if data_row_count > body_height && body_height > 0 {
        render_scrollbar(
            frame,
            area,
            inner.y + 1,
            body_height,
            offset,
            data_row_count,
        );
    }
}

fn render_pinned_total_row(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    cols: ColumnSet,
    widths: &[Constraint],
    spacing: usize,
) {
    let total_bg = theme::surface();
    let total_bar_style = Style::default()
        .fg(theme::fg_bright())
        .bg(total_bg)
        .add_modifier(Modifier::BOLD);
    let total_spec = build_total_row_spec(app, cols.ctx.show_delta);
    let total_row = Row::new(total_spec.to_cells(cols, "", 12, cols.widths.share))
        .height(1)
        .style(total_bar_style);
    let total_table = Table::new([total_row], widths.to_vec())
        .column_spacing(u16::try_from(spacing).unwrap_or(1))
        .style(total_bar_style);
    frame.render_widget(total_table, area);
}

fn render_scrollbar(
    frame: &mut Frame,
    table_area: Rect,
    track_top: u16,
    body_height: usize,
    offset: usize,
    total_rows: usize,
) {
    if table_area.width < 3 || body_height == 0 || total_rows <= body_height {
        return;
    }
    let thumb_len = ((body_height * body_height) / total_rows)
        .max(1)
        .min(body_height);
    let max_off = total_rows.saturating_sub(body_height).max(1);
    let travel = body_height.saturating_sub(thumb_len);
    let thumb_pos = (offset * travel + max_off / 2) / max_off;
    let x = table_area.x + table_area.width - 1;
    let buf = frame.buffer_mut();
    for i in thumb_pos..thumb_pos + thumb_len {
        let y = track_top + u16::try_from(i).unwrap_or(0);
        if y < table_area.y + table_area.height - 1 {
            buf[(x, y)]
                .set_symbol("┃")
                .set_fg(theme::accent())
                .set_bg(theme::bg());
        }
    }
}

fn apply_top_titles<'a>(
    mut block: Block<'a>,
    area: Rect,
    app: &App,
    profile_tab: Option<bool>,
) -> Block<'a> {
    let title_w = usize::from(area.width.saturating_sub(2));
    if let Some(ref breadcrumb) = app.drill_breadcrumb {
        let right_w = if area.width >= MIN_WIDTH_FOR_BACK_BUTTON {
            let hovered_back = matches!(app.hovered, Some(HoverTarget::TableBack)).then_some(());
            let back_b = back_button_builder();
            let rw = back_b.width();
            block = block.title_top(back_b.into_line(hovered_back.as_ref(), Alignment::Right));
            rw
        } else {
            0
        };
        let left_max = title_w.saturating_sub(right_w.saturating_add(1));
        if left_max >= 6 {
            let hovered_seg = match app.hovered {
                Some(HoverTarget::TableBreadcrumb(depth)) => Some(depth),
                _ => None,
            };
            let bc = breadcrumb_builder(breadcrumb, left_max);
            block = block.title_top(bc.into_line(hovered_seg.as_ref(), Alignment::Left));
        }
        return block;
    }

    let right_w = if area.width >= MIN_WIDTH_FOR_VIEW_TABS {
        let show_profile = profile_tab.filter(|_| area.width >= MIN_WIDTH_FOR_PROFILE_TAB);
        let hovered_tab = match app.hovered {
            Some(HoverTarget::TableTab(tab)) => Some(tab),
            _ => None,
        };
        let tabs_b = view_tabs_builder(app, show_profile);
        let rw = tabs_b.width();
        block = block.title_top(tabs_b.into_line(hovered_tab.as_ref(), Alignment::Right));
        rw
    } else {
        0
    };

    let scope_label = app.detail_scope_label();
    let raw_title = if app.show_sessions {
        format!("{scope_label} · Sessions")
    } else if app.show_history {
        format!("{scope_label} · History")
    } else if app.show_compare {
        match app.compare_period_label() {
            Some(cmp) => format!("{scope_label} · {cmp}"),
            None => scope_label,
        }
    } else {
        scope_label
    };
    let left_max = title_w.saturating_sub(right_w.saturating_add(1));
    if left_max >= 4 {
        let fitted = truncate_with_ellipsis(&raw_title, left_max.saturating_sub(2));
        block = block.title_top(Line::from(Span::styled(
            format!(" {fitted} "),
            theme::header(),
        )));
    }
    block
}

fn apply_bottom_titles<'a>(
    mut block: Block<'a>,
    area: Rect,
    app: &App,
    data_row_count: usize,
    body_height: usize,
    offset: usize,
    visible_end: usize,
) -> Block<'a> {
    if area.height < 4 {
        return block;
    }
    let title_w = usize::from(area.width.saturating_sub(2));
    let mut left_w = 0usize;
    if !app.show_sessions && area.width >= MIN_WIDTH_FOR_GROUP_PILL {
        let hovered_bottom = match app.hovered {
            Some(HoverTarget::TableGroupBy) => Some(BottomAction::CycleGroupBy),
            Some(HoverTarget::TableHistoryFoldAll) => Some(BottomAction::ToggleHistoryFoldAll),
            _ => None,
        };
        let left_b = bottom_left_builder(area, app);
        left_w = left_b.width();
        block = block.title_bottom(left_b.into_line(hovered_bottom.as_ref(), Alignment::Left));
    }

    if data_row_count > 0 {
        let counter = if data_row_count > body_height {
            format!(" {}–{} / {} ", offset + 1, visible_end, data_row_count)
        } else if app.show_sessions {
            let noun = if data_row_count == 1 {
                "session"
            } else {
                "sessions"
            };
            format!(" {data_row_count} {noun} ")
        } else if app.show_history {
            let n = app.history_summaries.len();
            let noun = if n == 1 { "period" } else { "periods" };
            format!(" {n} {noun} ")
        } else if app.group_by == GroupBy::Client {
            let noun = if data_row_count == 1 {
                "client"
            } else {
                "clients"
            };
            format!(" {data_row_count} {noun} ")
        } else {
            let noun = if data_row_count == 1 {
                "model"
            } else {
                "models"
            };
            format!(" {data_row_count} {noun} ")
        };
        let counter_w = display_width(&counter);
        if left_w + counter_w < title_w {
            block = block
                .title_bottom(Line::from(Span::styled(counter, theme::text_dim())).right_aligned());
        }
    }
    block
}

fn breadcrumb_builder(breadcrumb: &str, max_width: usize) -> LineBuilder<usize> {
    let dim = theme::text_dim();
    let header_style = theme::header();
    let parts: Vec<&str> = breadcrumb.split(" › ").collect();
    let total_parts = parts.len();
    let mut b = LineBuilder::new();
    if total_parts <= 1 || max_width <= 8 {
        let fitted = truncate_with_ellipsis(breadcrumb, max_width.saturating_sub(2));
        b.push_raw(format!(" {fitted} "), header_style);
        return b;
    }

    // Keep as many trailing segments as fit; prefix with "… › " if earlier ancestors were trimmed.
    let mut start_idx = 0usize;
    let build_full_width = |from: usize| -> usize {
        let prefix = if from > 0 { 6 } else { 1 }; // " … › " vs " "
        let segs: usize = parts[from..]
            .iter()
            .enumerate()
            .map(|(i, p)| display_width(p) + if i + 1 < parts[from..].len() { 3 } else { 0 })
            .sum();
        prefix + segs + 1
    };
    while start_idx + 1 < total_parts && build_full_width(start_idx) > max_width {
        start_idx += 1;
    }

    b.push_raw(" ", dim);
    if start_idx > 0 {
        b.push_action("…", dim, default_hover_style(dim), 0);
        b.push_raw(" › ", dim);
    }

    let rem_budget = max_width.saturating_sub(b.width() + 1);
    for (rel_idx, seg) in parts[start_idx..].iter().enumerate() {
        let depth = start_idx + rel_idx;
        let is_last = depth + 1 == total_parts;
        if rel_idx > 0 {
            b.push_raw(" › ", dim);
        }
        if is_last {
            let left_in_budget = max_width.saturating_sub(b.width() + 1).max(4);
            let fitted = truncate_with_ellipsis(seg, left_in_budget);
            b.push_raw(fitted, header_style);
        } else {
            let seg_max = rem_budget.saturating_sub(4).max(6);
            let fitted = truncate_with_ellipsis(seg, seg_max);
            b.push_action(fitted, dim, default_hover_style(dim), depth);
        }
    }
    b.push_raw(" ", dim);
    b
}

fn bottom_left_builder(area: Rect, app: &App) -> LineBuilder<BottomAction> {
    let dim = theme::text_dim();
    let ctrl_style = Style::default().fg(theme::fg()).bg(theme::bg());
    let mut b = LineBuilder::new();
    b.push_raw(" ", dim);
    let grp_label = match app.group_by {
        GroupBy::Model => "[by Model]",
        GroupBy::ModelClient => "[by Model+Client]",
        GroupBy::Client => "[by Client]",
    };
    b.push_action(
        grp_label,
        ctrl_style,
        default_hover_style(ctrl_style),
        BottomAction::CycleGroupBy,
    );
    if app.show_history
        && area.width >= MIN_WIDTH_FOR_FOLD_PILL
        && !app.history_summaries.is_empty()
    {
        b.push_raw("  ", dim);
        let all_collapsed = app
            .history_summaries
            .iter()
            .all(|s| app.collapsed_history_periods.contains(&s.date));
        let fold_label = if all_collapsed {
            "[▸ Expand]"
        } else {
            "[▾ Fold]"
        };
        b.push_action(
            fold_label,
            ctrl_style,
            default_hover_style(ctrl_style),
            BottomAction::ToggleHistoryFoldAll,
        );
    }
    b.push_raw(" ", dim);
    b
}

fn back_button_builder() -> LineBuilder<()> {
    let style = Style::default()
        .fg(theme::fg())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let mut b = LineBuilder::new();
    b.push_raw(" ", theme::text_dim());
    b.push_action("[← Back]", style, default_hover_style(style), ());
    b.push_raw(" ", theme::text_dim());
    b
}

fn view_tabs_builder(app: &App, profile_visible: Option<bool>) -> LineBuilder<TableTab> {
    let active_tab = if app.show_sessions {
        TableTab::Sessions
    } else if app.show_history {
        TableTab::History
    } else {
        TableTab::Models
    };
    let active_style = Style::default()
        .fg(theme::accent())
        .bg(theme::bg())
        .add_modifier(Modifier::BOLD);
    let dim = theme::text_dim();
    let tab_style = |active: bool| if active { active_style } else { dim };

    let mut b = LineBuilder::new();
    b.push_raw(" ", dim);
    let models_s = tab_style(active_tab == TableTab::Models);
    b.push_action(
        "Models",
        models_s,
        default_hover_style(models_s),
        TableTab::Models,
    );
    b.push_raw(" │ ", dim);
    let hist_s = tab_style(active_tab == TableTab::History);
    b.push_action(
        "History",
        hist_s,
        default_hover_style(hist_s),
        TableTab::History,
    );
    b.push_raw(" │ ", dim);
    let sess_s = tab_style(active_tab == TableTab::Sessions);
    b.push_action(
        "Sessions",
        sess_s,
        default_hover_style(sess_s),
        TableTab::Sessions,
    );
    if let Some(is_visible) = profile_visible {
        b.push_raw("  ", dim);
        let prof_s = tab_style(is_visible);
        b.push_action(
            "[Profile]",
            prof_s,
            default_hover_style(prof_s),
            TableTab::Profile,
        );
    }
    b.push_raw(" ", dim);
    b
}

fn build_total_row_spec(app: &App, show_delta: bool) -> TableRowSpec {
    let total_delta = show_delta.then(|| {
        if app.no_cost {
            format_token_delta_cell(app.detail_total_tokens, app.detail_prev_total_tokens)
        } else {
            format_cost_delta_cell(app.detail_total_cost, app.detail_prev_total_cost)
        }
    });
    let total_bg = theme::surface();
    let total_style = Style::default()
        .fg(theme::fg_bright())
        .bg(total_bg)
        .add_modifier(Modifier::BOLD);
    TableRowSpec {
        col0: "TOTAL".to_string(),
        date_col: String::new(),
        col1: String::new(),
        col2: String::new(),
        requests: app.detail_total_requests,
        input: app.detail_total_input,
        output: app.detail_total_output,
        cache_read: app.detail_total_cache_read,
        cache_write: app.detail_total_cache_write,
        thinking: app.detail_total_thinking,
        total: app.detail_total_tokens,
        cost: app.detail_total_cost,
        unpriced_requests: if app.no_cost {
            0
        } else {
            app.detail_total_unpriced
        },
        share_pct: Some(100.0),
        share_color: theme::accent(),
        drill_chevron: false,
        cost_scale: CostScale::Item,
        base_style: total_style,
        use_color: false,
        highlight_intensity: 0.0,
        is_total: true,
        is_selected: false,
        is_hovered: false,
        delta: total_delta,
    }
}

#[must_use]
pub(crate) fn is_table_empty(app: &App) -> bool {
    if app.show_sessions {
        app.detail_sessions.is_empty()
    } else if app.show_history {
        app.history_summaries.is_empty()
    } else {
        app.detail_models.is_empty()
    }
}

/// Resolve a pointer click on the usage table's top-right `[← Back]` control when drilled in.
#[must_use]
pub(crate) fn back_hit(area: Rect, app: &App, column: u16, row: u16) -> bool {
    if app.drill_breadcrumb.is_none() || area.width < MIN_WIDTH_FOR_BACK_BUTTON || row != area.y {
        return false;
    }
    back_button_builder()
        .hit_at(block_top_title_area(area), Alignment::Right, column, row)
        .is_some()
}

/// Resolve a pointer click/hover on a clickable breadcrumb segment in the top-left border.
#[must_use]
pub(crate) fn breadcrumb_hit_at(area: Rect, app: &App, column: u16, row: u16) -> Option<usize> {
    let breadcrumb = app.drill_breadcrumb.as_deref()?;
    if row != area.y || area.width < 12 {
        return None;
    }
    let title_w = usize::from(area.width.saturating_sub(2));
    let right_w = if area.width >= MIN_WIDTH_FOR_BACK_BUTTON {
        back_button_builder().width()
    } else {
        0
    };
    let left_max = title_w.saturating_sub(right_w.saturating_add(1));
    if left_max < 6 {
        return None;
    }
    breadcrumb_builder(breadcrumb, left_max).hit_at(
        block_top_title_area(area),
        Alignment::Left,
        column,
        row,
    )
}

/// Resolve a pointer coordinate on the usage table's top-right view tabs
/// (`Models │ History │ Sessions` plus optional `[Profile]` toggle pill).
#[must_use]
pub(crate) fn view_tab_at(
    area: Rect,
    app: &App,
    column: u16,
    row: u16,
    profile_tab_available: bool,
) -> Option<TableTab> {
    if app.drill_breadcrumb.is_some() || area.width < MIN_WIDTH_FOR_VIEW_TABS || row != area.y {
        return None;
    }
    let show_profile = profile_tab_available
        .then_some(false)
        .filter(|_| area.width >= MIN_WIDTH_FOR_PROFILE_TAB);
    view_tabs_builder(app, show_profile).hit_at(
        block_top_title_area(area),
        Alignment::Right,
        column,
        row,
    )
}

/// Resolve a click/hover on the bottom-left `[by ...]` grouping chip.
#[must_use]
pub(crate) fn group_by_hit(area: Rect, app: &App, column: u16, row: u16) -> bool {
    if app.show_sessions || area.height < 4 || area.width < MIN_WIDTH_FOR_GROUP_PILL {
        return false;
    }
    let bottom_y = area.y + area.height - 1;
    if row != bottom_y {
        return false;
    }
    let bottom_area = Rect::new(area.x + 1, bottom_y, area.width.saturating_sub(2), 1);
    bottom_left_builder(area, app).hit_at(bottom_area, Alignment::Left, column, row)
        == Some(BottomAction::CycleGroupBy)
}

/// Resolve a click/hover on the bottom-left `[▾ Fold]` / `[▸ Expand]` chip in History view.
#[must_use]
pub(crate) fn history_fold_hit(area: Rect, app: &App, column: u16, row: u16) -> bool {
    if !app.show_history
        || app.history_summaries.is_empty()
        || area.height < 4
        || area.width < MIN_WIDTH_FOR_FOLD_PILL
    {
        return false;
    }
    let bottom_y = area.y + area.height - 1;
    if row != bottom_y {
        return false;
    }
    let bottom_area = Rect::new(area.x + 1, bottom_y, area.width.saturating_sub(2), 1);
    bottom_left_builder(area, app).hit_at(bottom_area, Alignment::Left, column, row)
        == Some(BottomAction::ToggleHistoryFoldAll)
}

/// Return the period date when clicking the accordion chevron `▸`/`▾` on a History period row.
#[must_use]
pub(crate) fn history_chevron_at(
    area: Rect,
    app: &App,
    column: u16,
    row: u16,
) -> Option<NaiveDate> {
    if !app.show_history || app.history_summaries.is_empty() {
        return None;
    }
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if column < inner.x || column >= inner.x.saturating_add(2) {
        return None;
    }
    let row_idx = data_row_at(area, app, column, row)?;
    let mut cursor = 0usize;
    for summary in &app.history_summaries {
        if row_idx == cursor {
            return Some(summary.date);
        }
        cursor = cursor
            .saturating_add(1)
            .saturating_add(app.visible_models_len(summary));
        if cursor > row_idx {
            return None;
        }
    }
    None
}

/// Return the rendered column `SortColumn` under `(column, row)` on the table header row.
#[must_use]
pub(crate) fn column_at(area: Rect, app: &App, column: u16, row: u16) -> Option<SortColumn> {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if inner.height < 3 || inner.width < 20 || is_table_empty(app) || row != inner.y {
        return None;
    }
    let ctx = TableColumnContext::from_app(app);
    let cols = choose_columns_for_context(
        usize::from(inner.width),
        app.cached_column_widths,
        &app.config.columns,
        ctx,
    );
    let spacing = cols.effective_spacing(usize::from(inner.width));
    let header_rect = Rect::new(inner.x, inner.y, inner.width, 1);
    let rects = Layout::horizontal(cols.widths_for_area(usize::from(inner.width)))
        .spacing(u16::try_from(spacing).unwrap_or(1))
        .split(header_rect);
    cols.columns()
        .into_iter()
        .zip(rects.iter())
        .find_map(|((sort_col, _), &col_rect)| {
            rect_contains(col_rect, column, row).then_some(sort_col)
        })
}

/// Return the 0-based data-row index under `(column, row)`, accounting for
/// header, sticky `TOTAL`, and scroll offset. Excludes header, separator, and `TOTAL`.
#[must_use]
pub(crate) fn data_row_at(area: Rect, app: &App, column: u16, row: u16) -> Option<usize> {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    let body_h = usize::from(body_rows_capacity(area));
    if body_h == 0
        || inner.width < 20
        || is_table_empty(app)
        || column < inner.x
        || column >= inner.x.saturating_add(inner.width)
    {
        return None;
    }
    let data_count = app.selectable_row_count();
    let offset = usize::from(app.scroll_offset).min(data_count.saturating_sub(1));
    let visible_limit = body_h.min(data_count.saturating_sub(offset));
    let idx = body_row_index(inner.y, visible_limit, offset, row)?;
    (idx < data_count).then_some(idx)
}

/// Return the 0-based interactive data-row index under a terminal coordinate.
#[must_use]
pub(crate) fn row_at(area: Rect, app: &App, column: u16, row: u16) -> Option<usize> {
    data_row_at(area, app, column, row)
}

fn body_row_index(
    inner_y: u16,
    visible_rows: usize,
    scroll_offset: usize,
    row: u16,
) -> Option<usize> {
    let body_start = inner_y.saturating_add(1);
    let body_end = body_start.saturating_add(u16::try_from(visible_rows).unwrap_or(u16::MAX));
    (row >= body_start && row < body_end)
        .then(|| scroll_offset.saturating_add(usize::from(row - body_start)))
}

#[derive(Clone, Copy)]
enum RowSelection {
    None,
    Hovered,
    Selected,
}

impl RowSelection {
    const fn from_flags(is_selected: bool, is_hovered: bool) -> Self {
        if is_selected {
            Self::Selected
        } else if is_hovered {
            Self::Hovered
        } else {
            Self::None
        }
    }
}

#[derive(Clone, Copy)]
enum RowTone {
    Standard,
    Emphasized,
    Current,
}

fn row_base_style(selection: RowSelection, tone: RowTone) -> Style {
    match selection {
        RowSelection::Selected => Style::default()
            .fg(theme::selection_fg())
            .bg(theme::accent_dim())
            .add_modifier(Modifier::BOLD),
        RowSelection::Hovered | RowSelection::None => {
            let bg = if matches!(selection, RowSelection::Hovered) {
                theme::surface_hover()
            } else {
                theme::bg()
            };
            match tone {
                RowTone::Standard => Style::default().fg(theme::fg()).bg(bg),
                RowTone::Emphasized => Style::default()
                    .fg(theme::fg_bright())
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
                RowTone::Current => Style::default()
                    .fg(theme::accent())
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            }
        }
    }
}

fn share_pct_for(value: f64, total: f64) -> Option<f64> {
    if total > 0.0 && value >= 0.0 {
        Some(((value / total) * 100.0).clamp(0.0, 100.0))
    } else {
        None
    }
}

fn share_pct_for_row(
    no_cost: bool,
    cost: f64,
    tokens: u64,
    tot_cost: f64,
    tot_tok: u64,
) -> Option<f64> {
    if no_cost {
        share_pct_for(tokens as f64, tot_tok as f64)
    } else {
        share_pct_for(cost, tot_cost)
    }
}

fn build_visible_row_specs(
    app: &App,
    start: usize,
    end: usize,
    visible_selected: Option<usize>,
    cols: ColumnSet,
) -> Vec<TableRowSpec> {
    if start >= end {
        return Vec::new();
    }
    if app.show_sessions && !app.detail_sessions.is_empty() {
        build_visible_session_row_specs(app, start, end, visible_selected, cols)
    } else if app.show_history && !app.history_summaries.is_empty() {
        build_visible_history_row_specs(app, start, end, visible_selected)
    } else {
        build_visible_model_row_specs(app, start, end, visible_selected, cols.ctx.show_delta)
    }
}

fn build_visible_session_row_specs(
    app: &App,
    start: usize,
    end: usize,
    visible_selected: Option<usize>,
    cols: ColumnSet,
) -> Vec<TableRowSpec> {
    let end = end.min(app.detail_sessions.len());
    let drillable = app
        .drill_target
        .as_ref()
        .is_none_or(|t| t.session_id.is_none());
    let include_date_prefix = !cols.show_date && app.config.columns.date;
    (start..end)
        .map(|idx| {
            let sess = &app.detail_sessions[idx];
            let is_selected = visible_selected == Some(idx - start);
            let is_hovered = matches!(app.hovered, Some(HoverTarget::TableRow(row)) if row == idx);
            let raw_model = sess.effective_raw_dominant_model();
            let api = super::api_provider_label(raw_model).to_string();
            let client_label = if sess.raw_client.is_empty() {
                sess.client.clone()
            } else {
                display::display_client(&sess.raw_client).into_owned()
            };
            let date_str = sess.date.format("%m-%d").to_string();
            let base_label =
                format_session_label(&sess.session_id, &display::display_model(raw_model));
            let session_label = if include_date_prefix {
                format!("{date_str} {base_label}")
            } else {
                base_label
            };
            TableRowSpec {
                col0: session_label,
                date_col: date_str,
                col1: api.clone(),
                col2: client_label,
                requests: sess.request_count,
                input: sess.input_tokens,
                output: sess.output_tokens,
                cache_read: sess.cache_read_tokens,
                cache_write: sess.cache_creation_tokens,
                thinking: sess.thinking_tokens,
                total: sess.total_tokens,
                cost: sess.cost,
                unpriced_requests: if app.no_cost {
                    0
                } else {
                    sess.unpriced_requests
                },
                share_pct: share_pct_for_row(
                    app.no_cost,
                    sess.cost,
                    sess.total_tokens,
                    app.detail_total_cost,
                    app.detail_total_tokens,
                ),
                share_color: theme::provider_color(&api),
                drill_chevron: drillable,
                cost_scale: app.detail_cost_scale(),
                base_style: row_base_style(
                    RowSelection::from_flags(is_selected, is_hovered),
                    RowTone::Standard,
                ),
                use_color: !is_selected,
                highlight_intensity: 0.0,
                is_total: false,
                is_selected,
                is_hovered,
                delta: None,
            }
        })
        .collect()
}

fn build_visible_history_row_specs(
    app: &App,
    start: usize,
    end: usize,
    visible_selected: Option<usize>,
) -> Vec<TableRowSpec> {
    let mut specs = Vec::with_capacity(end.saturating_sub(start));
    let today = crate::timestamp::today_in(app.config.timezone);
    let mut cursor = 0usize;
    let is_weekly = app.history_uses_weekly();

    for summary in &app.history_summaries {
        let collapsed = app.collapsed_history_periods.contains(&summary.date);
        let visible_sub = if collapsed { 0 } else { summary.models.len() };
        let block_len = 1usize.saturating_add(visible_sub);
        let block_end = cursor.saturating_add(block_len);
        if block_end <= start {
            cursor = block_end;
            continue;
        }
        if cursor >= end {
            break;
        }

        let is_current = if is_weekly {
            let week_end = summary.date + chrono::Duration::days(6);
            today >= summary.date && today <= week_end
        } else {
            summary.date == today
        };

        let period_scale = if is_weekly {
            CostScale::Weekly {
                budget: app.config.budget.weekly,
            }
        } else {
            CostScale::Daily {
                budget: app.config.budget.daily,
            }
        };

        if cursor >= start && cursor < end {
            let rel = cursor - start;
            specs.push(build_history_period_spec(
                app,
                summary,
                cursor,
                visible_selected == Some(rel),
                period_scale,
                is_current,
                collapsed,
            ));
        }
        cursor = cursor.saturating_add(1);

        if !collapsed {
            for mu in &summary.models {
                if cursor >= end {
                    break;
                }
                if cursor >= start {
                    let rel = cursor - start;
                    specs.push(build_history_model_spec(
                        app,
                        summary,
                        mu,
                        cursor,
                        visible_selected == Some(rel),
                        is_current,
                    ));
                }
                cursor = cursor.saturating_add(1);
            }
        }
    }
    specs
}

fn build_history_period_spec(
    app: &App,
    summary: &crate::types::PeriodSummary,
    row_idx: usize,
    is_selected: bool,
    period_scale: CostScale,
    is_current: bool,
    collapsed: bool,
) -> TableRowSpec {
    let total =
        summary.total_input + summary.total_output + summary.total_cache() + summary.total_thinking;
    let is_hovered = matches!(app.hovered, Some(HoverTarget::TableRow(row)) if row == row_idx);
    let label = if collapsed {
        format!("▸ {} · {}m", summary.label, summary.models.len())
    } else {
        format!("▾ {}", summary.label)
    };
    TableRowSpec {
        col0: label,
        date_col: String::new(),
        col1: String::new(),
        col2: String::new(),
        requests: summary.total_requests,
        input: summary.total_input,
        output: summary.total_output,
        cache_read: summary.total_cache_read(),
        cache_write: summary.total_cache_creation(),
        thinking: summary.total_thinking,
        total,
        cost: summary.total_cost,
        unpriced_requests: if app.no_cost {
            0
        } else {
            summary.unpriced_requests
        },
        share_pct: share_pct_for_row(
            app.no_cost,
            summary.total_cost,
            total,
            app.detail_total_cost,
            app.detail_total_tokens,
        ),
        share_color: theme::accent(),
        drill_chevron: false,
        cost_scale: period_scale,
        base_style: row_base_style(
            RowSelection::from_flags(is_selected, is_hovered),
            if is_current {
                RowTone::Current
            } else {
                RowTone::Emphasized
            },
        ),
        use_color: !is_selected,
        highlight_intensity: 0.0,
        is_total: false,
        is_selected,
        is_hovered,
        delta: None,
    }
}

fn build_history_model_spec(
    app: &App,
    period: &crate::types::PeriodSummary,
    mu: &crate::types::ModelUsage,
    row_idx: usize,
    is_selected: bool,
    is_current: bool,
) -> TableRowSpec {
    let intensity = if is_current {
        app.highlight_intensity(&RowKey::from(mu))
    } else {
        0.0
    };
    let (name_col, api_col, client_col) = model_columns(app.group_by, mu, "  ");
    let is_hovered = matches!(app.hovered, Some(HoverTarget::TableRow(row)) if row == row_idx);
    let total = mu.total_tokens();
    let period_total_tokens =
        period.total_input + period.total_output + period.total_cache() + period.total_thinking;
    let share_color = if api_col.is_empty() {
        theme::accent()
    } else {
        theme::provider_color(&api_col)
    };
    TableRowSpec {
        col0: name_col,
        date_col: String::new(),
        col1: api_col,
        col2: client_col,
        requests: mu.request_count,
        input: mu.input_tokens,
        output: mu.output_tokens,
        cache_read: mu.cache_read_tokens,
        cache_write: mu.cache_creation_tokens,
        thinking: mu.thinking_tokens,
        total,
        cost: mu.cost_usd,
        unpriced_requests: if app.no_cost { 0 } else { mu.unpriced_requests },
        share_pct: share_pct_for_row(
            app.no_cost,
            mu.cost_usd,
            total,
            period.total_cost,
            period_total_tokens,
        ),
        share_color,
        drill_chevron: false,
        cost_scale: CostScale::Item,
        base_style: row_base_style(
            RowSelection::from_flags(is_selected, is_hovered),
            RowTone::Standard,
        ),
        use_color: !is_selected,
        highlight_intensity: if is_selected { 0.0 } else { intensity },
        is_total: false,
        is_selected,
        is_hovered,
        delta: None,
    }
}

fn build_visible_model_row_specs(
    app: &App,
    start: usize,
    end: usize,
    visible_selected: Option<usize>,
    show_delta: bool,
) -> Vec<TableRowSpec> {
    let end = end.min(app.detail_models.len());
    let has_prev = app.detail_prev_total_cost.is_some();
    let drillable = app
        .drill_target
        .as_ref()
        .is_none_or(|t| t.session_id.is_none());
    (start..end)
        .map(|idx| {
            let mu = &app.detail_models[idx];
            let total = mu.total_tokens();
            let (name_col, api_col, client_col) = model_columns(app.group_by, mu, "");
            let row_key = RowKey::from(mu);
            let intensity = app.highlight_intensity(&row_key);
            let is_selected = visible_selected == Some(idx - start);
            let is_hovered = matches!(app.hovered, Some(HoverTarget::TableRow(row)) if row == idx);
            let delta = show_delta.then(|| {
                if has_prev {
                    let key = model_compare_key(mu, app.group_by);
                    if app.no_cost {
                        let prev = app.prev_model_tokens.get(&key).copied().unwrap_or(0);
                        format_token_delta_cell(total, Some(prev))
                    } else {
                        let prev = app.prev_model_costs.get(&key).copied().unwrap_or(0.0);
                        format_cost_delta_cell(mu.cost_usd, Some(prev))
                    }
                } else {
                    DeltaCell::none()
                }
            });
            let share_color = if api_col.is_empty() {
                theme::accent()
            } else {
                theme::provider_color(&api_col)
            };
            TableRowSpec {
                col0: name_col,
                date_col: String::new(),
                col1: api_col,
                col2: client_col,
                requests: mu.request_count,
                input: mu.input_tokens,
                output: mu.output_tokens,
                cache_read: mu.cache_read_tokens,
                cache_write: mu.cache_creation_tokens,
                thinking: mu.thinking_tokens,
                total,
                cost: mu.cost_usd,
                unpriced_requests: if app.no_cost { 0 } else { mu.unpriced_requests },
                share_pct: share_pct_for_row(
                    app.no_cost,
                    mu.cost_usd,
                    total,
                    app.detail_total_cost,
                    app.detail_total_tokens,
                ),
                share_color,
                drill_chevron: drillable,
                cost_scale: app.detail_cost_scale(),
                base_style: row_base_style(
                    RowSelection::from_flags(is_selected, is_hovered),
                    RowTone::Standard,
                ),
                use_color: !is_selected,
                highlight_intensity: if is_selected { 0.0 } else { intensity },
                is_total: false,
                is_selected,
                is_hovered,
                delta,
            }
        })
        .collect()
}

fn model_columns(
    group_by: GroupBy,
    mu: &crate::types::ModelUsage,
    prefix: &str,
) -> (String, String, String) {
    let api_label = if mu.model.is_empty() && mu.raw_model.is_empty() {
        String::new()
    } else {
        super::api_provider_label(mu.effective_raw_model()).to_string()
    };
    match group_by {
        GroupBy::Model => (
            format!("{prefix}{}", display::display_model(&mu.model)),
            api_label,
            String::new(),
        ),
        GroupBy::ModelClient => (
            format!("{prefix}{}", display::display_model(&mu.model)),
            api_label,
            display::display_client(&mu.provider).into_owned(),
        ),
        GroupBy::Client => (
            format!("{prefix}{}", display::display_client(&mu.provider)),
            String::new(),
            String::new(),
        ),
    }
}

// ── Row & Column management ───────────────────────────────────────────────

#[derive(Debug, Clone)]
struct TableRowSpec {
    col0: String,
    date_col: String,
    col1: String,
    col2: String,
    requests: u64,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    thinking: u64,
    total: u64,
    cost: f64,
    unpriced_requests: u64,
    share_pct: Option<f64>,
    share_color: Color,
    drill_chevron: bool,
    cost_scale: CostScale,
    base_style: Style,
    use_color: bool,
    highlight_intensity: f64,
    is_total: bool,
    is_selected: bool,
    is_hovered: bool,
    delta: Option<DeltaCell>,
}

impl TableRowSpec {
    fn to_cells(
        &self,
        cols: ColumnSet,
        filter: &str,
        col0_width: usize,
        share_width: usize,
    ) -> Vec<Cell<'static>> {
        if self.is_total {
            cols.build_total_row(self)
        } else {
            cols.build_row(self, filter, col0_width, share_width)
        }
    }
}

fn display_width(s: &str) -> usize {
    Span::raw(s).width()
}

fn truncate_with_ellipsis(s: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if display_width(s) <= max_width {
        return s.to_string();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let budget = max_width - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let mut buf = [0u8; 4];
        let cw = display_width(ch.encode_utf8(&mut buf));
        if used + cw > budget {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

fn elide_middle(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars || max_chars <= 5 {
        return chars.into_iter().take(max_chars).collect();
    }
    let head = (max_chars - 1) / 2;
    let tail = max_chars - 1 - head;
    let prefix: String = chars[..head].iter().collect();
    let suffix: String = chars[chars.len() - tail..].iter().collect();
    format!("{prefix}…{suffix}")
}

fn find_ci_match_ranges(haystack: &str, needle: &str) -> Vec<(usize, usize)> {
    let needle_trimmed = needle.trim();
    if needle_trimmed.is_empty() || haystack.is_empty() {
        return Vec::new();
    }
    let h_chars: Vec<(usize, char)> = haystack.char_indices().collect();
    let h_lower: Vec<char> = h_chars
        .iter()
        .flat_map(|&(_, c)| c.to_lowercase())
        .collect();
    let n_lower: Vec<char> = needle_trimmed
        .chars()
        .flat_map(char::to_lowercase)
        .collect();
    if n_lower.is_empty() || h_lower.len() != h_chars.len() || n_lower.len() > h_lower.len() {
        // Fallback byte-safe ASCII match if case folding changed char length.
        let h_ascii = haystack.to_ascii_lowercase();
        let n_ascii = needle_trimmed.to_ascii_lowercase();
        if !haystack.is_ascii() || n_ascii.is_empty() {
            return Vec::new();
        }
        let mut ranges = Vec::new();
        let mut pos = 0usize;
        while let Some(found) = h_ascii[pos..].find(&n_ascii) {
            let start = pos + found;
            let end = start + n_ascii.len();
            ranges.push((start, end));
            pos = end;
        }
        return ranges;
    }

    let mut ranges = Vec::new();
    let mut i = 0usize;
    while i + n_lower.len() <= h_lower.len() {
        if h_lower[i..i + n_lower.len()] == n_lower[..] {
            let start_byte = h_chars[i].0;
            let end_byte = if i + n_lower.len() < h_chars.len() {
                h_chars[i + n_lower.len()].0
            } else {
                haystack.len()
            };
            ranges.push((start_byte, end_byte));
            i += n_lower.len();
        } else {
            i += 1;
        }
    }
    ranges
}

fn highlighted_text_line(
    text: &str,
    base_style: Style,
    filter: &str,
    is_selected: bool,
) -> Line<'static> {
    let ranges = find_ci_match_ranges(text, filter);
    if ranges.is_empty() {
        return Line::from(Span::styled(text.to_string(), base_style));
    }
    let hl_style = if is_selected {
        base_style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        base_style
            .fg(theme::yellow())
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    };
    let mut spans = Vec::new();
    let mut cursor = 0usize;
    for (start, end) in ranges {
        if start > cursor {
            spans.push(Span::styled(text[cursor..start].to_string(), base_style));
        }
        spans.push(Span::styled(text[start..end].to_string(), hl_style));
        cursor = end;
    }
    if cursor < text.len() {
        spans.push(Span::styled(text[cursor..].to_string(), base_style));
    }
    Line::from(spans)
}

/// Natural column widths derived from headers and formatted cell contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ColumnWidths {
    model_min: usize,
    date: usize,
    api: usize,
    client: usize,
    requests: usize,
    input_raw: usize,
    input_no_read: usize,
    input_no_write: usize,
    input_folded: usize,
    output_raw: usize,
    output_folded: usize,
    cache_read: usize,
    cache_write: usize,
    cache_hit: usize,
    thinking: usize,
    total: usize,
    share: usize,
    avg_per_req: usize,
    cost: usize,
}

impl Default for ColumnWidths {
    fn default() -> Self {
        Self {
            model_min: 12,
            date: display_width("Date"),
            api: display_width("API"),
            client: display_width("Client"),
            requests: display_width("Reqs"),
            input_raw: display_width("Input"),
            input_no_read: display_width("Input*"),
            input_no_write: display_width("Input*"),
            input_folded: display_width("Input*"),
            output_raw: display_width("Output"),
            output_folded: display_width("Output*"),
            cache_read: display_width("C.Read"),
            cache_write: display_width("C.Write"),
            cache_hit: display_width("Cache%"),
            thinking: display_width("Think"),
            total: display_width("Total"),
            share: SHARE_WIDTH_COMPACT,
            avg_per_req: display_width("$/req"),
            cost: display_width("Cost"),
        }
    }
}

impl ColumnWidths {
    /// Legacy fixed defaults for width-invariant tests.
    #[cfg(test)]
    #[must_use]
    const fn legacy_default() -> Self {
        Self {
            model_min: 12,
            date: 5,
            api: 12,
            client: 14,
            requests: 6,
            input_raw: 8,
            input_no_read: 8,
            input_no_write: 8,
            input_folded: 8,
            output_raw: 8,
            output_folded: 8,
            cache_read: 8,
            cache_write: 8,
            cache_hit: 7,
            thinking: 8,
            total: 8,
            share: SHARE_WIDTH_COMPACT,
            avg_per_req: 6,
            cost: 10,
        }
    }

    /// Precompute natural column widths over ALL rows in the active table view,
    /// including the trailing `TOTAL` row, so column widths never jump while
    /// scrolling and rendering stays O(visible_rows).
    #[must_use]
    pub(crate) fn from_app(app: &App) -> Self {
        let mut w = Self::default();
        let ctx = TableColumnContext::from_app(app);
        let mut max_col0 = display_width(ctx.col0_label()).saturating_add(1);
        let chevron_pad = if app
            .drill_target
            .as_ref()
            .is_none_or(|t| t.session_id.is_none())
        {
            2
        } else {
            0
        };

        if app.show_sessions && !app.detail_sessions.is_empty() {
            w.collect_session_widths(app, &mut max_col0, chevron_pad);
            w.model_min = max_col0.clamp(14, 18);
        } else if app.show_history && !app.history_summaries.is_empty() {
            w.collect_history_widths(app, &mut max_col0);
            w.model_min = max_col0.clamp(14, 20);
        } else {
            w.collect_model_widths(app, &mut max_col0, chevron_pad);
            w.model_min = max_col0.clamp(12, 18);
        }

        // Always include the trailing TOTAL row so its width never clips or jumps.
        w.update_row(
            "",
            "",
            app.detail_total_requests,
            app.detail_total_input,
            app.detail_total_output,
            app.detail_total_cache_read,
            app.detail_total_cache_write,
            app.detail_total_thinking,
            app.detail_total_tokens,
            app.detail_total_cost,
            if app.no_cost {
                0
            } else {
                app.detail_total_unpriced
            },
            app.no_cost,
            true,
        );
        w.api = w.api.min(MAX_API_COL_WIDTH);
        w.client = w.client.min(MAX_CLIENT_COL_WIDTH);
        w.reserve_sort_arrow(app.sort_column, ctx);
        w
    }

    fn collect_session_widths(&mut self, app: &App, max_col0: &mut usize, chevron_pad: usize) {
        for sess in &app.detail_sessions {
            let api = super::api_provider_label(sess.effective_raw_dominant_model());
            let client = if sess.raw_client.is_empty() {
                std::borrow::Cow::Borrowed(sess.client.as_str())
            } else {
                display::display_client(&sess.raw_client)
            };
            let label = format_session_label(
                &sess.session_id,
                &display::display_model(sess.effective_raw_dominant_model()),
            );
            *max_col0 = (*max_col0).max(display_width(&label) + chevron_pad);
            self.date = self.date.max(5);
            self.update_row(
                api,
                client.as_ref(),
                sess.request_count,
                sess.input_tokens,
                sess.output_tokens,
                sess.cache_read_tokens,
                sess.cache_creation_tokens,
                sess.thinking_tokens,
                sess.total_tokens,
                sess.cost,
                if app.no_cost {
                    0
                } else {
                    sess.unpriced_requests
                },
                app.no_cost,
                false,
            );
        }
    }

    fn collect_history_widths(&mut self, app: &App, max_col0: &mut usize) {
        for summary in &app.history_summaries {
            let collapsed = app.collapsed_history_periods.contains(&summary.date);
            let period_label = if collapsed {
                format!("▸ {} · {}m", summary.label, summary.models.len())
            } else {
                format!("▾ {}", summary.label)
            };
            *max_col0 = (*max_col0).max(display_width(&period_label));
            let total = summary.total_input
                + summary.total_output
                + summary.total_cache()
                + summary.total_thinking;
            self.update_row(
                "",
                "",
                summary.total_requests,
                summary.total_input,
                summary.total_output,
                summary.total_cache_read(),
                summary.total_cache_creation(),
                summary.total_thinking,
                total,
                summary.total_cost,
                if app.no_cost {
                    0
                } else {
                    summary.unpriced_requests
                },
                app.no_cost,
                false,
            );
            if !collapsed {
                for mu in &summary.models {
                    let (name_col, api_col, client_col) = model_columns(app.group_by, mu, "  ");
                    *max_col0 = (*max_col0).max(display_width(&name_col));
                    self.update_row(
                        &api_col,
                        &client_col,
                        mu.request_count,
                        mu.input_tokens,
                        mu.output_tokens,
                        mu.cache_read_tokens,
                        mu.cache_creation_tokens,
                        mu.thinking_tokens,
                        mu.total_tokens(),
                        mu.cost_usd,
                        if app.no_cost { 0 } else { mu.unpriced_requests },
                        app.no_cost,
                        false,
                    );
                }
            }
        }
    }

    fn collect_model_widths(&mut self, app: &App, max_col0: &mut usize, chevron_pad: usize) {
        for mu in &app.detail_models {
            let (name_col, api_col, client_col) = model_columns(app.group_by, mu, "");
            *max_col0 = (*max_col0).max(display_width(&name_col) + chevron_pad);
            self.update_row(
                &api_col,
                &client_col,
                mu.request_count,
                mu.input_tokens,
                mu.output_tokens,
                mu.cache_read_tokens,
                mu.cache_creation_tokens,
                mu.thinking_tokens,
                mu.total_tokens(),
                mu.cost_usd,
                if app.no_cost { 0 } else { mu.unpriced_requests },
                app.no_cost,
                false,
            );
        }
    }

    fn reserve_sort_arrow(&mut self, col: SortColumn, ctx: TableColumnContext) {
        let need = display_width(col.label_for(ctx.no_cost)).saturating_add(1);
        match col {
            SortColumn::Name => {
                let col0_need = display_width(ctx.col0_label()).saturating_add(1);
                self.model_min = self.model_min.max(col0_need);
            }
            SortColumn::Date => self.date = self.date.max(need),
            SortColumn::Api => self.api = self.api.max(need).min(MAX_API_COL_WIDTH),
            SortColumn::Client => self.client = self.client.max(need).min(MAX_CLIENT_COL_WIDTH),
            SortColumn::Requests => self.requests = self.requests.max(need),
            SortColumn::Input => {
                let raw_need = display_width("Input").saturating_add(1);
                let folded_need = if ctx.has_cache {
                    display_width("Input*").saturating_add(1)
                } else {
                    raw_need
                };
                self.input_raw = self.input_raw.max(raw_need);
                self.input_no_read = self.input_no_read.max(folded_need);
                self.input_no_write = self.input_no_write.max(folded_need);
                self.input_folded = self.input_folded.max(folded_need);
            }
            SortColumn::Output => {
                let raw_need = display_width("Output").saturating_add(1);
                let folded_need = if ctx.has_thinking {
                    display_width("Output*").saturating_add(1)
                } else {
                    raw_need
                };
                self.output_raw = self.output_raw.max(raw_need);
                self.output_folded = self.output_folded.max(folded_need);
            }
            SortColumn::CacheRead => self.cache_read = self.cache_read.max(need),
            SortColumn::CacheWrite => self.cache_write = self.cache_write.max(need),
            SortColumn::CacheHit => self.cache_hit = self.cache_hit.max(need),
            SortColumn::Thinking => self.thinking = self.thinking.max(need),
            SortColumn::Total => self.total = self.total.max(need),
            SortColumn::Share => self.share = self.share.max(need),
            SortColumn::AvgPerReq => self.avg_per_req = self.avg_per_req.max(need),
            SortColumn::Cost => self.cost = self.cost.max(need),
            SortColumn::Delta => {}
        }
    }

    #[cfg(test)]
    #[must_use]
    fn from_rows(rows: &[TableRowSpec]) -> Self {
        let mut w = Self::default();
        for row in rows {
            w.update_row(
                &row.col1,
                &row.col2,
                row.requests,
                row.input,
                row.output,
                row.cache_read,
                row.cache_write,
                row.thinking,
                row.total,
                row.cost,
                row.unpriced_requests,
                false,
                row.is_total,
            );
        }
        w
    }

    #[allow(clippy::too_many_arguments)]
    fn update_row(
        &mut self,
        col1: &str,
        col2: &str,
        requests: u64,
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        thinking: u64,
        total: u64,
        cost: f64,
        unpriced_requests: u64,
        no_cost: bool,
        is_total: bool,
    ) {
        self.api = self.api.max(display_width(col1));
        self.client = self.client.max(display_width(col2));
        if is_total || requests > 0 {
            self.requests = self
                .requests
                .max(display_width(&format_tokens_short(requests)));
        }
        self.input_raw = self
            .input_raw
            .max(display_width(&format_tokens_short(input)));
        self.input_no_read = self.input_no_read.max(display_width(&format_tokens_short(
            input.saturating_add(cache_read),
        )));
        self.input_no_write = self.input_no_write.max(display_width(&format_tokens_short(
            input.saturating_add(cache_write),
        )));
        self.input_folded = self.input_folded.max(display_width(&format_tokens_short(
            input.saturating_add(cache_read).saturating_add(cache_write),
        )));
        self.output_raw = self
            .output_raw
            .max(display_width(&format_tokens_short(output)));
        self.output_folded = self.output_folded.max(display_width(&format_tokens_short(
            output.saturating_add(thinking),
        )));
        self.cache_read = self
            .cache_read
            .max(display_width(&format_tokens_short(cache_read)));
        self.cache_write = self
            .cache_write
            .max(display_width(&format_tokens_short(cache_write)));
        self.cache_hit = self.cache_hit.max(display_width(&format_cache_hit(
            input,
            cache_read,
            cache_write,
        )));
        self.thinking = self
            .thinking
            .max(display_width(&format_tokens_short(thinking)));
        self.total = self.total.max(display_width(&format_tokens_short(total)));

        let avg_str = format_avg_per_req(requests, unpriced_requests, cost, total, no_cost);
        self.avg_per_req = self.avg_per_req.max(display_width(&avg_str));

        let cost_str = format_cost_cell_text(cost, unpriced_requests);
        self.cost = self.cost.max(display_width(&cost_str));
    }

    #[must_use]
    const fn input_width(self, show_cache_read: bool, show_cache_write: bool) -> usize {
        match (show_cache_read, show_cache_write) {
            (true, true) => self.input_raw,
            (true, false) => self.input_no_write,
            (false, true) => self.input_no_read,
            (false, false) => self.input_folded,
        }
    }

    #[must_use]
    const fn output_width(self, show_thinking: bool) -> usize {
        if show_thinking {
            self.output_raw
        } else {
            self.output_folded
        }
    }
}

fn format_cost_cell_text(cost: f64, unpriced_requests: u64) -> String {
    if unpriced_requests > 0 && cost == 0.0 {
        "—".to_string()
    } else if unpriced_requests > 0 {
        format!("~{}", format_cost(cost))
    } else {
        format_cost(cost)
    }
}

fn format_avg_per_req(
    requests: u64,
    unpriced_requests: u64,
    cost: f64,
    total_tokens: u64,
    no_cost: bool,
) -> String {
    if requests == 0 {
        "—".to_string()
    } else if no_cost {
        format_tokens_short(total_tokens / requests)
    } else if unpriced_requests > 0 && cost == 0.0 {
        "—".to_string()
    } else if unpriced_requests > 0 {
        let priced_reqs = requests.saturating_sub(unpriced_requests).max(1);
        format!("~{}", format_cost(cost / (priced_reqs as f64)))
    } else {
        format_cost(cost / (requests as f64))
    }
}

/// Compact comparison badge rendered in the `Δ%` column.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DeltaCell {
    text: String,
    color: Color,
}

impl DeltaCell {
    fn none() -> Self {
        Self {
            text: "—".to_string(),
            color: theme::dim(),
        }
    }
}

#[must_use]
fn format_cost_delta_cell(current: f64, prev: Option<f64>) -> DeltaCell {
    let Some(prev) = prev else {
        return DeltaCell::none();
    };
    if current <= 1e-9 && prev <= 1e-9 {
        return DeltaCell::none();
    }
    let Some(pct) = compute_cost_delta_pct(current, prev) else {
        return DeltaCell {
            text: "new".to_string(),
            color: theme::yellow(),
        };
    };
    format_pct_cell(pct)
}

#[must_use]
fn format_token_delta_cell(current: u64, prev: Option<u64>) -> DeltaCell {
    let Some(prev) = prev else {
        return DeltaCell::none();
    };
    if current == 0 && prev == 0 {
        return DeltaCell::none();
    }
    let Some(pct) = compute_tokens_delta_pct(current, prev) else {
        return DeltaCell {
            text: "new".to_string(),
            color: theme::yellow(),
        };
    };
    format_pct_cell(pct)
}

#[must_use]
fn format_pct_cell(pct: f64) -> DeltaCell {
    let (text, color) = theme::format_pct_delta(pct);
    DeltaCell { text, color }
}

/// Which columns to display, based on available width and view context.
#[derive(Debug, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)]
struct ColumnSet {
    show_date: bool,
    show_share: bool,
    show_api: bool,
    show_client: bool,
    show_input: bool,
    show_output: bool,
    show_cache_read: bool,
    show_cache_write: bool,
    show_cache_hit: bool,
    show_thinking: bool,
    show_requests: bool,
    show_avg_per_req: bool,
    show_total: bool,
    show_cost: bool,
    show_delta: bool,
    widths: ColumnWidths,
    ctx: TableColumnContext,
}

#[derive(Debug, Clone, Copy)]
enum AdmissionStep {
    Date,
    Share,
    Requests,
    InputOutput,
    CacheHit,
    Api,
    Client,
    AvgPerReq,
    CacheReadWrite,
    Thinking,
}

impl ColumnSet {
    #[must_use]
    fn base(
        mut widths: ColumnWidths,
        available_width: usize,
        cfg: &ColumnConfig,
        ctx: TableColumnContext,
    ) -> Self {
        let mut show_total = cfg.total_tokens;
        let show_cost = cfg.cost && !ctx.no_cost;
        let show_delta = ctx.show_delta && available_width >= 40;
        let mut base_other = 0usize;
        if show_total {
            base_other = base_other.saturating_add(widths.total).saturating_add(1);
        }
        if show_cost {
            base_other = base_other.saturating_add(widths.cost).saturating_add(1);
        }
        if show_delta {
            base_other = base_other.saturating_add(7).saturating_add(1);
        }
        if show_total && show_cost && base_other.saturating_add(5) > available_width {
            show_total = false;
            base_other = base_other.saturating_sub(widths.total.saturating_add(1));
        }
        if widths.model_min.saturating_add(base_other) > available_width {
            let rem = available_width.saturating_sub(base_other);
            widths.model_min = rem.min(widths.model_min);
        }
        Self {
            show_date: false,
            show_share: false,
            show_api: false,
            show_client: false,
            show_input: false,
            show_output: false,
            show_cache_read: false,
            show_cache_write: false,
            show_cache_hit: false,
            show_thinking: false,
            show_requests: false,
            show_avg_per_req: false,
            show_total,
            show_cost,
            show_delta,
            widths,
            ctx,
        }
    }

    #[must_use]
    const fn with_step_masked(mut self, step: AdmissionStep, cfg: &ColumnConfig) -> Option<Self> {
        match step {
            AdmissionStep::Date => {
                if !cfg.date || !self.ctx.allow_date() {
                    return None;
                }
                self.show_date = true;
            }
            AdmissionStep::Share => {
                if self.ctx.no_cost && !cfg.total_tokens {
                    return None;
                }
                self.show_share = true;
            }
            AdmissionStep::Requests => {
                if !cfg.requests {
                    return None;
                }
                if matches!(self.ctx.view, TableViewMode::Sessions) && !self.ctx.has_requests {
                    return None;
                }
                self.show_requests = true;
            }
            AdmissionStep::InputOutput => {
                if !cfg.input && !cfg.output {
                    return None;
                }
                self.show_input = cfg.input;
                self.show_output = cfg.output;
            }
            AdmissionStep::CacheHit => {
                if !cfg.cache_hit {
                    return None;
                }
                self.show_cache_hit = true;
            }
            AdmissionStep::Api => {
                if !cfg.api_provider || !self.ctx.allow_api() {
                    return None;
                }
                self.show_api = true;
            }
            AdmissionStep::Client => {
                if !cfg.client || !self.ctx.allow_client() {
                    return None;
                }
                self.show_client = true;
            }
            AdmissionStep::AvgPerReq => {
                if !self.ctx.has_requests || !cfg.requests {
                    return None;
                }
                self.show_avg_per_req = true;
            }
            AdmissionStep::CacheReadWrite => {
                if !cfg.cache_read && !cfg.cache_write {
                    return None;
                }
                self.show_cache_read = cfg.cache_read;
                self.show_cache_write = cfg.cache_write;
            }
            AdmissionStep::Thinking => {
                if !cfg.thinking || !self.ctx.has_thinking {
                    return None;
                }
                self.show_thinking = true;
            }
        }
        Some(self)
    }

    #[must_use]
    fn min_total_width_with_spacing(self, spacing: usize) -> usize {
        let widths = self.widths_with_share(self.widths.share);
        let col_sum: usize = widths
            .iter()
            .map(|c| match *c {
                Constraint::Length(n) | Constraint::Min(n) => usize::from(n),
                _ => 0,
            })
            .sum();
        col_sum.saturating_add(widths.len().saturating_sub(1).saturating_mul(spacing))
    }

    #[must_use]
    fn min_total_width(self) -> usize {
        self.min_total_width_with_spacing(1)
    }

    #[must_use]
    fn effective_spacing(self, available_width: usize) -> usize {
        if self.min_total_width_with_spacing(2) <= available_width {
            2
        } else {
            1
        }
    }

    #[must_use]
    fn effective_share_width(self, available_width: usize) -> usize {
        if !self.show_share {
            return self.widths.share;
        }
        let extra = SHARE_WIDTH_WIDE.saturating_sub(self.widths.share);
        if extra > 0
            && self
                .min_total_width_with_spacing(2)
                .saturating_add(extra + 16)
                <= available_width
        {
            SHARE_WIDTH_WIDE
        } else {
            self.widths.share
        }
    }

    /// Input and Output values as displayed.
    #[must_use]
    fn folded_in_out(
        self,
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        thinking: u64,
    ) -> (u64, u64) {
        let mut shown_input = input;
        if !self.show_cache_read {
            shown_input = shown_input.saturating_add(cache_read);
        }
        if !self.show_cache_write {
            shown_input = shown_input.saturating_add(cache_write);
        }
        let shown_output = if self.show_thinking {
            output
        } else {
            output.saturating_add(thinking)
        };
        (shown_input, shown_output)
    }

    #[must_use]
    fn header_label(self, col: SortColumn) -> &'static str {
        match col {
            SortColumn::Name => self.ctx.col0_label(),
            SortColumn::Input
                if self.ctx.has_cache && (!self.show_cache_read || !self.show_cache_write) =>
            {
                "Input*"
            }
            SortColumn::Output if self.ctx.has_thinking && !self.show_thinking => "Output*",
            other => other.label_for(self.ctx.no_cost),
        }
    }

    #[must_use]
    fn columns(self) -> Vec<(SortColumn, &'static str)> {
        let mut h = vec![(SortColumn::Name, self.header_label(SortColumn::Name))];
        if self.show_date {
            h.push((SortColumn::Date, self.header_label(SortColumn::Date)));
        }
        if self.show_api {
            h.push((SortColumn::Api, self.header_label(SortColumn::Api)));
        }
        if self.show_client {
            h.push((SortColumn::Client, self.header_label(SortColumn::Client)));
        }
        if self.show_requests {
            h.push((
                SortColumn::Requests,
                self.header_label(SortColumn::Requests),
            ));
        }
        if self.show_input {
            h.push((SortColumn::Input, self.header_label(SortColumn::Input)));
        }
        if self.show_output {
            h.push((SortColumn::Output, self.header_label(SortColumn::Output)));
        }
        if self.show_cache_read {
            h.push((
                SortColumn::CacheRead,
                self.header_label(SortColumn::CacheRead),
            ));
        }
        if self.show_cache_write {
            h.push((
                SortColumn::CacheWrite,
                self.header_label(SortColumn::CacheWrite),
            ));
        }
        if self.show_cache_hit {
            h.push((
                SortColumn::CacheHit,
                self.header_label(SortColumn::CacheHit),
            ));
        }
        if self.show_thinking {
            h.push((
                SortColumn::Thinking,
                self.header_label(SortColumn::Thinking),
            ));
        }
        if self.show_avg_per_req {
            h.push((
                SortColumn::AvgPerReq,
                self.header_label(SortColumn::AvgPerReq),
            ));
        }
        if self.show_total {
            h.push((SortColumn::Total, self.header_label(SortColumn::Total)));
        }
        if self.show_share {
            h.push((SortColumn::Share, self.header_label(SortColumn::Share)));
        }
        if self.show_cost {
            h.push((SortColumn::Cost, self.header_label(SortColumn::Cost)));
        }
        if self.show_delta {
            h.push((SortColumn::Delta, self.header_label(SortColumn::Delta)));
        }
        h
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn headers(self) -> Vec<String> {
        self.columns()
            .into_iter()
            .map(|(_, label)| label.to_string())
            .collect()
    }

    #[allow(clippy::cast_possible_truncation)]
    fn widths_with_share(self, share_w: usize) -> Vec<Constraint> {
        let cw = self.widths;
        let to_u16 = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
        let mut w: Vec<Constraint> = vec![Constraint::Min(to_u16(cw.model_min))];
        if self.show_date {
            w.push(Constraint::Length(to_u16(cw.date)));
        }
        if self.show_api {
            w.push(Constraint::Length(to_u16(cw.api)));
        }
        if self.show_client {
            w.push(Constraint::Length(to_u16(cw.client)));
        }
        if self.show_requests {
            w.push(Constraint::Length(to_u16(cw.requests)));
        }
        if self.show_input {
            w.push(Constraint::Length(to_u16(
                cw.input_width(self.show_cache_read, self.show_cache_write),
            )));
        }
        if self.show_output {
            w.push(Constraint::Length(to_u16(
                cw.output_width(self.show_thinking),
            )));
        }
        if self.show_cache_read {
            w.push(Constraint::Length(to_u16(cw.cache_read)));
        }
        if self.show_cache_write {
            w.push(Constraint::Length(to_u16(cw.cache_write)));
        }
        if self.show_cache_hit {
            w.push(Constraint::Length(to_u16(cw.cache_hit)));
        }
        if self.show_thinking {
            w.push(Constraint::Length(to_u16(cw.thinking)));
        }
        if self.show_avg_per_req {
            w.push(Constraint::Length(to_u16(cw.avg_per_req)));
        }
        if self.show_total {
            w.push(Constraint::Length(to_u16(cw.total)));
        }
        if self.show_share {
            w.push(Constraint::Length(to_u16(share_w)));
        }
        if self.show_cost {
            w.push(Constraint::Length(to_u16(cw.cost)));
        }
        if self.show_delta {
            w.push(Constraint::Length(7));
        }
        w
    }

    fn widths_for_area(self, available_width: usize) -> Vec<Constraint> {
        let share_w = self.effective_share_width(available_width);
        self.widths_with_share(share_w)
    }

    #[cfg(test)]
    fn widths(self) -> Vec<Constraint> {
        self.widths_with_share(self.widths.share)
    }

    #[allow(clippy::too_many_lines)]
    fn build_row(
        self,
        spec: &TableRowSpec,
        filter: &str,
        col0_width: usize,
        share_width: usize,
    ) -> Vec<Cell<'static>> {
        let mut cells: Vec<Cell> = Vec::new();
        let name_style = if spec.highlight_intensity > 0.4 {
            spec.base_style.add_modifier(Modifier::BOLD)
        } else {
            spec.base_style
        };

        // Column 0: optional drill chevron + ellipsized label with search highlight.
        let mut col0_spans = Vec::new();
        let text_budget = col0_width.saturating_sub(if spec.drill_chevron { 2 } else { 0 });
        if spec.drill_chevron {
            let chev_color = if spec.is_selected {
                theme::selection_fg()
            } else if spec.is_hovered {
                theme::accent()
            } else {
                theme::dim()
            };
            col0_spans.push(Span::styled("▸ ", spec.base_style.fg(chev_color)));
        }
        let col0_text = truncate_with_ellipsis(&spec.col0, text_budget);
        let text_line = highlighted_text_line(&col0_text, name_style, filter, spec.is_selected);
        col0_spans.extend(text_line.spans);
        cells.push(Cell::from(Line::from(col0_spans)));

        if self.show_date {
            let date_style = if spec.is_selected {
                name_style
            } else {
                name_style.fg(theme::dim())
            };
            cells.push(Cell::from(Span::styled(spec.date_col.clone(), date_style)));
        }
        if self.show_api {
            let api_text = truncate_with_ellipsis(&spec.col1, self.widths.api);
            let api_style = if spec.use_color && !api_text.is_empty() {
                name_style.fg(theme::provider_color(&spec.col1))
            } else {
                name_style
            };
            cells.push(Cell::from(highlighted_text_line(
                &api_text,
                api_style,
                filter,
                spec.is_selected,
            )));
        }
        if self.show_client {
            let client_text = truncate_with_ellipsis(&spec.col2, self.widths.client);
            cells.push(Cell::from(highlighted_text_line(
                &client_text,
                name_style,
                filter,
                spec.is_selected,
            )));
        }
        if self.show_requests {
            let s = if spec.requests > 0 {
                format_tokens_short(spec.requests)
            } else {
                "—".to_string()
            };
            let style = if spec.requests == 0 && spec.use_color {
                spec.base_style.fg(theme::dim())
            } else {
                apply_highlight(spec.base_style, spec.highlight_intensity)
            };
            cells.push(right_cell(s, style));
        }

        let (shown_input, shown_output) = self.folded_in_out(
            spec.input,
            spec.output,
            spec.cache_read,
            spec.cache_write,
            spec.thinking,
        );
        if self.show_input {
            cells.push(token_cell(
                shown_input,
                spec.base_style,
                spec.use_color,
                spec.highlight_intensity,
            ));
        }
        if self.show_output {
            cells.push(token_cell(
                shown_output,
                spec.base_style,
                spec.use_color,
                spec.highlight_intensity,
            ));
        }
        if self.show_cache_read {
            cells.push(token_cell(
                spec.cache_read,
                spec.base_style,
                spec.use_color,
                spec.highlight_intensity,
            ));
        }
        if self.show_cache_write {
            cells.push(token_cell(
                spec.cache_write,
                spec.base_style,
                spec.use_color,
                spec.highlight_intensity,
            ));
        }
        if self.show_cache_hit {
            cells.push(build_cache_hit_cell(
                spec.input,
                spec.cache_read,
                spec.cache_write,
                spec.base_style,
                spec.use_color,
                spec.highlight_intensity,
            ));
        }
        if self.show_thinking {
            cells.push(token_cell(
                spec.thinking,
                spec.base_style,
                spec.use_color,
                spec.highlight_intensity,
            ));
        }
        if self.show_avg_per_req {
            let avg_s = format_avg_per_req(
                spec.requests,
                spec.unpriced_requests,
                spec.cost,
                spec.total,
                self.ctx.no_cost,
            );
            let unpriced_zero = !self.ctx.no_cost && spec.unpriced_requests > 0 && spec.cost == 0.0;
            let style = if (spec.requests == 0 || unpriced_zero) && spec.use_color {
                spec.base_style.fg(theme::dim())
            } else {
                apply_highlight(spec.base_style, spec.highlight_intensity)
            };
            cells.push(right_cell(avg_s, style));
        }
        if self.show_total {
            cells.push(token_cell(
                spec.total,
                spec.base_style,
                spec.use_color,
                spec.highlight_intensity,
            ));
        }
        if self.show_share {
            cells.push(build_share_cell(
                spec.share_pct,
                spec.share_color,
                spec.base_style,
                spec.use_color,
                share_width,
            ));
        }
        if self.show_cost {
            cells.push(build_cost_cell(
                spec.cost,
                spec.unpriced_requests,
                spec.cost_scale,
                spec.base_style,
                spec.use_color,
                spec.highlight_intensity,
            ));
        }
        if self.show_delta {
            let (text, fg) = spec
                .delta
                .as_ref()
                .map_or(("—", theme::dim()), |d| (d.text.as_str(), d.color));
            let delta_style = if spec.use_color {
                spec.base_style.fg(fg)
            } else {
                spec.base_style
            };
            cells.push(right_cell(text.to_string(), delta_style));
        }
        cells
    }

    fn build_total_row(self, spec: &TableRowSpec) -> Vec<Cell<'static>> {
        let style = spec.base_style;
        let mut cells: Vec<Cell> = vec![Cell::from(Span::styled("TOTAL", style))];
        if self.show_date {
            cells.push(Cell::from(Span::styled("", style)));
        }
        if self.show_api {
            cells.push(Cell::from(Span::styled("", style)));
        }
        if self.show_client {
            cells.push(Cell::from(Span::styled("", style)));
        }
        if self.show_requests {
            let s = if spec.requests > 0 {
                format_tokens_short(spec.requests)
            } else {
                "—".to_string()
            };
            cells.push(right_cell(s, style));
        }
        let (shown_input, shown_output) = self.folded_in_out(
            spec.input,
            spec.output,
            spec.cache_read,
            spec.cache_write,
            spec.thinking,
        );
        if self.show_input {
            cells.push(right_cell(format_tokens_short(shown_input), style));
        }
        if self.show_output {
            cells.push(right_cell(format_tokens_short(shown_output), style));
        }
        if self.show_cache_read {
            cells.push(right_cell(format_tokens_short(spec.cache_read), style));
        }
        if self.show_cache_write {
            cells.push(right_cell(format_tokens_short(spec.cache_write), style));
        }
        if self.show_cache_hit {
            cells.push(right_cell(
                format_cache_hit(spec.input, spec.cache_read, spec.cache_write),
                style,
            ));
        }
        if self.show_thinking {
            cells.push(right_cell(format_tokens_short(spec.thinking), style));
        }
        if self.show_avg_per_req {
            cells.push(right_cell(
                format_avg_per_req(
                    spec.requests,
                    spec.unpriced_requests,
                    spec.cost,
                    spec.total,
                    self.ctx.no_cost,
                ),
                style,
            ));
        }
        if self.show_total {
            cells.push(right_cell(format_tokens_short(spec.total), style));
        }
        if self.show_share {
            cells.push(right_cell("100%".to_string(), style));
        }
        if self.show_cost {
            cells.push(right_cell(
                format_cost_cell_text(spec.cost, spec.unpriced_requests),
                style,
            ));
        }
        if self.show_delta {
            let (text, fg) = spec
                .delta
                .as_ref()
                .map_or(("—", theme::dim()), |d| (d.text.as_str(), d.color));
            cells.push(right_cell(text.to_string(), style.fg(fg)));
        }
        cells
    }
}

fn right_cell(text: String, style: Style) -> Cell<'static> {
    Cell::from(Line::from(Span::styled(text, style)).right_aligned())
}

fn token_cell(n: u64, base_style: Style, use_color: bool, intensity: f64) -> Cell<'static> {
    let s = format_tokens_short(n);
    let normal_style = if use_color {
        base_style.fg(theme::tokens_color(n))
    } else {
        base_style
    };
    let style = apply_highlight(normal_style, intensity);
    right_cell(s, style)
}

fn build_cache_hit_cell(
    input: u64,
    cache_read: u64,
    cache_write: u64,
    base_style: Style,
    use_color: bool,
    intensity: f64,
) -> Cell<'static> {
    let s = format_cache_hit(input, cache_read, cache_write);
    let normal_style = if use_color {
        let fg = match cache_hit_pct(input, cache_read, cache_write) {
            Some(pct) if pct >= 70.0 => theme::green(),
            Some(pct) if pct >= 30.0 => theme::yellow(),
            None | Some(_) => theme::dim(),
        };
        base_style.fg(fg)
    } else {
        base_style
    };
    right_cell(s, apply_highlight(normal_style, intensity))
}

fn build_share_cell(
    share_pct: Option<f64>,
    bar_color: Color,
    base_style: Style,
    use_color: bool,
    col_width: usize,
) -> Cell<'static> {
    let bar_len = col_width.saturating_sub(5);
    let pct_str = share_pct.map_or_else(|| "  —%".to_string(), |p| format!("{p:>3.0}%"));
    if bar_len == 0 {
        return right_cell(pct_str, base_style);
    }
    let filled = share_pct.map_or(0, |p| {
        (((p / 100.0) * (bar_len as f64)).round() as usize).min(bar_len)
    });
    let empty = bar_len.saturating_sub(filled);
    let pct_style = if use_color {
        base_style.fg(theme::dim())
    } else {
        base_style
    };
    let fill_style = if use_color {
        base_style.fg(bar_color)
    } else {
        base_style
    };
    let empty_style = if use_color {
        base_style.fg(theme::empty_cell_color())
    } else {
        base_style
    };
    let mut spans = vec![Span::styled(format!("{pct_str} "), pct_style)];
    if filled > 0 {
        spans.push(Span::styled("█".repeat(filled), fill_style));
    }
    if empty > 0 {
        spans.push(Span::styled("░".repeat(empty), empty_style));
    }
    Cell::from(Line::from(spans).right_aligned())
}

fn build_cost_cell(
    cost: f64,
    unpriced_requests: u64,
    cost_scale: CostScale,
    base_style: Style,
    use_color: bool,
    highlight_intensity: f64,
) -> Cell<'static> {
    let cost_s = format_cost_cell_text(cost, unpriced_requests);
    let normal_cost = if unpriced_requests > 0 && cost == 0.0 {
        if use_color {
            base_style.fg(theme::dim())
        } else {
            base_style
        }
    } else if use_color {
        base_style.fg(theme::cost_color_for(cost, cost_scale))
    } else {
        base_style
    };
    let cost_style = apply_highlight(normal_cost, highlight_intensity);
    right_cell(cost_s, cost_style)
}

/// Choose which columns to display using dynamic natural column widths,
/// config-masked non-blocking admission, view context, and Compare `Δ%`.
#[must_use]
fn choose_columns_for_context(
    width: usize,
    natural_widths: ColumnWidths,
    cfg: &ColumnConfig,
    ctx: TableColumnContext,
) -> ColumnSet {
    let mut cols = ColumnSet::base(natural_widths, width, cfg, ctx);
    for step in [
        AdmissionStep::Date,
        AdmissionStep::Share,
        AdmissionStep::Requests,
        AdmissionStep::InputOutput,
        AdmissionStep::CacheHit,
        AdmissionStep::Api,
        AdmissionStep::Client,
        AdmissionStep::AvgPerReq,
        AdmissionStep::CacheReadWrite,
        AdmissionStep::Thinking,
    ] {
        let Some(candidate) = cols.with_step_masked(step, cfg) else {
            continue;
        };
        if candidate.min_total_width() <= width {
            cols = candidate;
        }
    }
    cols
}

#[cfg(test)]
#[must_use]
fn choose_columns_with_compare(width: usize, show_compare: bool) -> ColumnSet {
    choose_columns_for_context(
        width,
        ColumnWidths::legacy_default(),
        &ColumnConfig::default(),
        TableColumnContext::for_test(TableViewMode::Models(GroupBy::ModelClient), show_compare),
    )
}

#[cfg(test)]
#[must_use]
fn choose_columns_for(width: usize, natural_widths: ColumnWidths, cfg: &ColumnConfig) -> ColumnSet {
    choose_columns_for_context(
        width,
        natural_widths,
        cfg,
        TableColumnContext::for_test(TableViewMode::Models(GroupBy::ModelClient), false),
    )
}

#[cfg(test)]
#[must_use]
fn choose_columns_with_config(width: usize, cfg: &ColumnConfig) -> ColumnSet {
    choose_columns_for(width, ColumnWidths::legacy_default(), cfg)
}

#[cfg(test)]
#[must_use]
fn choose_columns(width: usize) -> ColumnSet {
    choose_columns_with_config(width, &ColumnConfig::default())
}

/// Apply the live update highlight effect while preserving `normal.bg`.
fn apply_highlight(normal: Style, intensity: f64) -> Style {
    if intensity <= 0.0 {
        return normal;
    }
    let normal_fg = normal.fg.unwrap_or_else(theme::fg);
    let animated = theme::highlight_cell(intensity, normal_fg);
    match normal.bg {
        Some(bg) => animated.bg(bg),
        None => animated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_row_index_skips_header_and_applies_scroll() {
        assert_eq!(body_row_index(4, 7, 3, 4), None);
        assert_eq!(body_row_index(4, 7, 3, 5), Some(3));
        assert_eq!(body_row_index(4, 7, 3, 11), Some(9));
        assert_eq!(body_row_index(4, 7, 3, 12), None);
    }

    #[test]
    fn masks_metric_columns_with_persisted_visibility() {
        let mut config = ColumnConfig::default();
        config.requests = false;
        config.total_tokens = false;
        config.cost = false;

        // Disabling Reqs, Total, and Cost frees width budget so C.Read, C.Write, and Think fit at 105 cols.
        let columns = choose_columns_with_config(105, &config);

        assert_eq!(
            columns.headers(),
            [
                "Model", "API", "Client", "Input", "Output", "C.Read", "C.Write", "Cache%",
                "Think", "Share"
            ]
        );
        assert_eq!(columns.headers().len(), columns.widths().len());
        assert!(columns.min_total_width() <= 105);
    }

    #[test]
    fn disabling_api_client_reqs_frees_budget_for_cache_and_thinking() {
        let full = ColumnConfig::default();
        let cols_full = choose_columns_with_config(85, &full);
        assert!(
            !cols_full.show_cache_read && !cols_full.show_cache_write && !cols_full.show_thinking
        );

        let masked = ColumnConfig {
            api_provider: false,
            client: false,
            requests: false,
            ..ColumnConfig::default()
        };
        let cols_masked = choose_columns_with_config(98, &masked);
        assert!(cols_masked.show_cache_read);
        assert!(cols_masked.show_cache_write);
        assert!(cols_masked.show_thinking);
        assert!(cols_masked.min_total_width() <= 98);
    }

    #[test]
    fn group_by_tailors_columns_and_suppresses_empty_metadata() {
        let cfg = ColumnConfig::default();
        let by_model = choose_columns_for_context(
            130,
            ColumnWidths::legacy_default(),
            &cfg,
            TableColumnContext::for_test(TableViewMode::Models(GroupBy::Model), false),
        );
        assert!(by_model.show_api);
        assert!(!by_model.show_client);
        assert_eq!(by_model.headers()[0], "Model");

        let by_client = choose_columns_for_context(
            130,
            ColumnWidths::legacy_default(),
            &cfg,
            TableColumnContext::for_test(TableViewMode::Models(GroupBy::Client), false),
        );
        assert!(!by_client.show_api);
        assert!(!by_client.show_client);
        assert_eq!(by_client.headers()[0], "Client");
    }

    #[test]
    fn no_cost_suppresses_cost_column_and_uses_tok_per_req_label() {
        let cfg = ColumnConfig::default();
        let ctx = TableColumnContext {
            view: TableViewMode::Models(GroupBy::ModelClient),
            no_cost: true,
            show_delta: false,
            has_cache: true,
            has_thinking: false,
            has_requests: true,
        };
        let cols = choose_columns_for_context(130, ColumnWidths::legacy_default(), &cfg, ctx);
        assert!(!cols.show_cost);
        assert!(!cols.show_thinking);
        assert!(cols.headers().contains(&"Tok/r".to_string()));
        assert!(!cols.headers().contains(&"Cost".to_string()));
    }

    #[test]
    fn narrow_layout_still_applies_visibility_choices() {
        let mut config = ColumnConfig::default();
        config.cost = false;

        let columns = choose_columns_with_config(22, &config);

        assert_eq!(columns.headers(), ["Model", "Total"]);
        assert_eq!(columns.headers().len(), columns.widths().len());
    }

    #[test]
    fn wide_layout_shows_cache_and_thinking_and_folded_headers() {
        let config = ColumnConfig::default();
        let wide = choose_columns_with_config(140, &config);
        assert!(wide.show_cache_read && wide.show_cache_write && wide.show_thinking);
        assert!(wide.headers().contains(&"Input".to_string()));
        assert!(wide.headers().contains(&"Output".to_string()));
        assert!(wide.headers().contains(&"Share".to_string()));
        assert!(wide.headers().contains(&"$/req".to_string()));

        let medium = choose_columns_with_config(88, &config);
        assert!(medium.show_input && !medium.show_cache_read && !medium.show_thinking);
        assert!(medium.headers().contains(&"Input*".to_string()));
        assert!(medium.headers().contains(&"Output*".to_string()));
    }

    #[test]
    fn hidden_cache_and_thinking_fold_into_input_and_output() {
        let config = ColumnConfig::default();

        let narrow = choose_columns_with_config(88, &config);
        assert_eq!(narrow.folded_in_out(100, 20, 300, 40, 5), (440, 25));

        let wide = choose_columns_with_config(140, &config);
        assert_eq!(wide.folded_in_out(100, 20, 300, 40, 5), (100, 20));

        let partial = ColumnConfig {
            cache_write: false,
            ..ColumnConfig::default()
        };
        let partial = choose_columns_with_config(140, &partial);
        assert_eq!(partial.folded_in_out(100, 20, 300, 40, 5), (140, 20));
    }

    #[test]
    fn choose_columns_fits_within_available_width() {
        for width in 20..=160 {
            let widths = choose_columns(width).widths();
            let col_sum: u16 = widths
                .iter()
                .map(|c| match *c {
                    Constraint::Length(n) | Constraint::Min(n) => n,
                    _ => 0,
                })
                .sum();
            let spacing = widths.len().saturating_sub(1);
            let min_width = usize::from(col_sum) + spacing;
            assert!(
                min_width <= width,
                "width {width}: required {min_width} exceeds available {width}"
            );
        }
    }

    #[test]
    fn visible_token_columns_always_add_up_to_total() {
        let (input, output, cache_read, cache_write, thinking) = (100, 20, 300, 40, 5);
        let total = input + output + cache_read + cache_write + thinking;

        for width in 20..=160 {
            for toggles in 0u32..32 {
                let config = ColumnConfig {
                    cache_read: toggles & 1 != 0,
                    cache_write: toggles & 2 != 0,
                    thinking: toggles & 4 != 0,
                    cache_hit: toggles & 8 != 0,
                    requests: toggles & 16 != 0,
                    ..ColumnConfig::default()
                };
                let columns = choose_columns_with_config(width, &config);
                if !(columns.show_input && columns.show_output) {
                    continue;
                }

                let (shown_input, shown_output) =
                    columns.folded_in_out(input, output, cache_read, cache_write, thinking);
                let visible = shown_input
                    + shown_output
                    + if columns.show_cache_read {
                        cache_read
                    } else {
                        0
                    }
                    + if columns.show_cache_write {
                        cache_write
                    } else {
                        0
                    }
                    + if columns.show_thinking { thinking } else { 0 };
                assert_eq!(visible, total, "width {width}, toggles {toggles:#07b}");
            }
        }
    }

    #[test]
    fn atomic_pairs_and_wide_values_never_clip_across_widths() {
        use ratatui::buffer::Buffer;
        use ratatui::widgets::Widget;

        let wide_row = TableRowSpec {
            col0: "opus-4-6".to_string(),
            date_col: String::new(),
            col1: "Vertex AI".to_string(),
            col2: "GitHub Copilot".to_string(),
            requests: 1_250_000,
            input: 250_000_000_000,
            output: 50_000_000_000,
            cache_read: 900_000_000_000,
            cache_write: 50_000_000_000,
            thinking: 12_000_000_000,
            total: 1_262_000_000_000,
            cost: 123_456_789.0,
            unpriced_requests: 0,
            share_pct: Some(85.0),
            share_color: Color::Cyan,
            drill_chevron: false,
            cost_scale: CostScale::Item,
            base_style: Style::default(),
            use_color: false,
            highlight_intensity: 0.0,
            is_total: false,
            is_selected: false,
            is_hovered: false,
            delta: None,
        };
        let huge_cost_row = TableRowSpec {
            total: 125_000_000_000_000,
            cost: 1_234_567_890.0,
            ..wide_row.clone()
        };

        let natural = ColumnWidths::from_rows(&[wide_row.clone(), huge_cost_row]);
        assert_eq!(natural.total, 9);
        assert_eq!(natural.cost, 11);

        let all_cols = ColumnConfig::default();
        for width in 32..=150 {
            let cols = choose_columns_for(width, natural, &all_cols);
            assert_eq!(cols.show_input, cols.show_output);
            assert_eq!(cols.show_cache_read, cols.show_cache_write);
            assert!(cols.min_total_width() <= width);
        }

        for width in [36_u16, 150_u16] {
            let cols = choose_columns_for(usize::from(width), natural, &all_cols);
            let header = Row::new(cols.headers().into_iter().map(Cell::from));
            let row = Row::new(wide_row.to_cells(cols, "", 14, cols.widths.share));
            let area = Rect::new(0, 0, width, 2);
            let mut buf = Buffer::empty(area);
            let table = Table::new([row], cols.widths()).header(header);
            Widget::render(table, area, &mut buf);
            let rendered: String = (0..area.width)
                .map(|x| buf[(x, 1)].symbol())
                .collect::<String>();
            assert!(rendered.contains("$123456789"), "{rendered}");
            assert!(rendered.contains("1262.0B"), "{rendered}");
        }
    }

    #[test]
    fn column_widths_use_unicode_display_width() {
        let row = TableRowSpec {
            col0: "model".to_string(),
            date_col: String::new(),
            col1: "東京API".to_string(),
            col2: "日本語クライアント".to_string(),
            requests: 1,
            input: 10,
            output: 5,
            cache_read: 0,
            cache_write: 0,
            thinking: 0,
            total: 15,
            cost: 0.01,
            unpriced_requests: 0,
            share_pct: Some(100.0),
            share_color: Color::Cyan,
            drill_chevron: false,
            cost_scale: CostScale::Item,
            base_style: Style::default(),
            use_color: false,
            highlight_intensity: 0.0,
            is_total: false,
            is_selected: false,
            is_hovered: false,
            delta: None,
        };
        let widths = ColumnWidths::from_rows(&[row]);
        assert_eq!(widths.api, 7);
        assert_eq!(widths.client, 18);
    }

    #[test]
    fn sessions_view_renders_date_reqs_and_inferred_api_provider() {
        use crossterm::event::{KeyCode, KeyEvent};
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(
            &crate::config::Config::default(),
            crate::tui::app::Scope::Today,
        );
        app.handle_key_for_test(KeyEvent::from(KeyCode::Char('e')));
        assert!(app.show_sessions);
        assert!(!app.detail_sessions.is_empty());

        let area = Rect::new(0, 0, 120, 16);
        assert_eq!(row_at(area, &app, 5, 2), Some(0));

        let backend = TestBackend::new(120, 16);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, area, &app))
            .expect("draw sessions");
        let buf = terminal.backend().buffer();
        let all_text: String = (0..16)
            .map(|y| (0..120).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all_text.contains("Session"), "{all_text}");
        assert!(all_text.contains("Date"), "{all_text}");
        assert!(all_text.contains("Anthropic"), "{all_text}");
        assert!(all_text.contains("Vertex AI"), "{all_text}");
    }

    #[test]
    fn history_period_rows_support_hover_and_accordion_chevron() {
        use crossterm::event::{KeyCode, KeyEvent};

        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(
            &crate::config::Config::default(),
            crate::tui::app::Scope::Month,
        );
        app.handle_key_for_test(KeyEvent::from(KeyCode::Char('h')));
        assert!(app.show_history);
        assert!(!app.history_summaries.is_empty());

        let area = Rect::new(0, 0, 100, 16);
        assert_eq!(row_at(area, &app, 5, 2), Some(0));
        assert_eq!(row_at(area, &app, 5, 3), Some(1));
        assert_eq!(
            history_chevron_at(area, &app, 1, 2),
            Some(app.history_summaries[0].date)
        );
        assert_eq!(history_chevron_at(area, &app, 6, 2), None);
    }

    #[test]
    fn unpriced_zero_and_partial_cost_rows_render_clearly() {
        use ratatui::buffer::Buffer;
        use ratatui::widgets::Widget;

        let columns = choose_columns_with_config(100, &ColumnConfig::default());
        let header = Row::new(columns.headers().into_iter().map(Cell::from));
        let zero_spec = TableRowSpec {
            col0: "custom-local".to_string(),
            date_col: String::new(),
            col1: String::new(),
            col2: "Custom".to_string(),
            requests: 2,
            input: 100,
            output: 50,
            cache_read: 0,
            cache_write: 0,
            thinking: 0,
            total: 150,
            cost: 0.0,
            unpriced_requests: 2,
            share_pct: Some(0.0),
            share_color: Color::Gray,
            drill_chevron: false,
            cost_scale: CostScale::Item,
            base_style: Style::default(),
            use_color: false,
            highlight_intensity: 0.0,
            is_total: false,
            is_selected: false,
            is_hovered: false,
            delta: None,
        };
        let partial_spec = TableRowSpec {
            cost: 4.5,
            unpriced_requests: 1,
            ..zero_spec.clone()
        };
        let total_spec = TableRowSpec {
            is_total: true,
            ..zero_spec.clone()
        };

        let area = Rect::new(0, 0, 100, 4);
        let mut buf = Buffer::empty(area);
        let table = Table::new(
            [
                Row::new(zero_spec.to_cells(columns, "", 20, columns.widths.share)),
                Row::new(partial_spec.to_cells(columns, "", 20, columns.widths.share)),
                Row::new(total_spec.to_cells(columns, "", 20, columns.widths.share)),
            ],
            columns.widths(),
        )
        .header(header);
        Widget::render(table, area, &mut buf);

        let row_str =
            |y: u16| -> String { (0..area.width).map(|x| buf[(x, y)].symbol()).collect() };
        assert!(row_str(1).contains('—'));
        assert!(!row_str(1).contains("$0.00"));
        assert!(row_str(2).contains("~$4.50"));
        assert!(row_str(3).contains('—'));
    }

    #[test]
    fn choose_columns_with_compare_preserves_width_invariants() {
        for width in 32..=150 {
            let cols = choose_columns_with_compare(width, true);
            let widths = cols.widths();
            assert_eq!(cols.headers().len(), widths.len());
            let col_sum: u16 = widths
                .iter()
                .map(|c| match *c {
                    Constraint::Length(n) | Constraint::Min(n) => n,
                    _ => 0,
                })
                .sum();
            let spacing = widths.len().saturating_sub(1);
            let min_width = usize::from(col_sum) + spacing;
            assert!(min_width <= width, "width {width}");
            if width >= 40 {
                assert!(cols.show_delta);
                assert_eq!(cols.headers().last().map(String::as_str), Some("Δ%"));
            }
        }
    }

    #[test]
    fn format_delta_cell_handles_increase_decrease_new_and_none() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        theme::set_theme(crate::config::TuiTheme::Dark);
        assert_eq!(format_cost_delta_cell(13.2, Some(10.0)).text, "+32%");
        assert_eq!(format_cost_delta_cell(8.5, Some(10.0)).text, "-15%");
        assert_eq!(
            format_cost_delta_cell(8.5, Some(10.0)).color,
            theme::green()
        );
        assert_eq!(format_cost_delta_cell(5.0, Some(0.0)).text, "new");
        assert_eq!(format_cost_delta_cell(0.0, Some(0.0)).text, "—");
        assert_eq!(format_cost_delta_cell(5.0, None).text, "—");
        assert_eq!(format_cost_delta_cell(200.0, Some(1.0)).text, "+999%+");
    }

    #[test]
    fn rendered_headers_tabs_bottom_controls_and_sticky_total_align() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(
            &crate::config::Config::default(),
            crate::tui::app::Scope::Month,
        );
        app.show_compare = true;
        app.sort_column = SortColumn::Total;
        app.sort_descending = true;
        app.cached_column_widths = ColumnWidths::from_app(&app);

        for width in [80_u16, 120_u16, 160_u16] {
            let area = Rect::new(0, 0, width, 16);
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 16)).unwrap();
            terminal
                .draw(|f| render_with_profile_tab(f, area, &app, Some(false)))
                .unwrap();
            let buf = terminal.backend().buffer();
            let top_row: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
            let header_row: String = (0..width).map(|x| buf[(x, 1)].symbol()).collect();
            let bottom_row: String = (0..width).map(|x| buf[(x, 15)].symbol()).collect();

            assert!(top_row.contains("Models"));
            assert!(top_row.contains("History"));
            assert!(top_row.contains("Sessions"));
            assert!(top_row.contains("[Profile]"));
            assert!(bottom_row.contains("[by "), "bottom={bottom_row}");
            for (needle, expected) in [
                ("Models", TableTab::Models),
                ("History", TableTab::History),
                ("Sessions", TableTab::Sessions),
                ("[Profile]", TableTab::Profile),
            ] {
                let byte_idx = top_row.find(needle).unwrap();
                let col = top_row[..byte_idx].chars().count() as u16 + 1;
                assert_eq!(
                    view_tab_at(area, &app, col, 0, true),
                    Some(expected),
                    "tab {needle} at width {width}"
                );
            }

            let grp_idx = bottom_row.find("[by ").unwrap();
            let grp_col = bottom_row[..grp_idx].chars().count() as u16 + 2;
            assert!(group_by_hit(area, &app, grp_col, 15));

            assert!(header_row.contains("Total▼"), "{header_row}");
            for (needle, expected) in [
                ("Model", SortColumn::Name),
                ("Total▼", SortColumn::Total),
                ("Share", SortColumn::Share),
                ("Cost", SortColumn::Cost),
                ("Δ%", SortColumn::Delta),
            ] {
                if let Some(byte_idx) = header_row.find(needle) {
                    let col = header_row[..byte_idx].chars().count() as u16;
                    assert_eq!(
                        column_at(area, &app, col, 1),
                        Some(expected),
                        "column {needle} at width {width} row `{header_row}`"
                    );
                }
            }
        }

        // Drilled state shows clickable breadcrumb + [← Back] pill matching hits.
        app.drill_breadcrumb = Some("This Month › claude-sonnet-4".to_string());
        let area = Rect::new(0, 0, 100, 16);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 16)).unwrap();
        terminal
            .draw(|f| render_with_profile_tab(f, area, &app, Some(false)))
            .unwrap();
        let buf = terminal.backend().buffer();
        let top_row: String = (0..100).map(|x| buf[(x, 0)].symbol()).collect();
        let back_idx = top_row.find("[← Back]").expect("[← Back]");
        let back_col = top_row[..back_idx].chars().count() as u16 + 2;
        assert!(back_hit(area, &app, back_col, 0));

        let root_idx = top_row.find("This Month").expect("breadcrumb root");
        let root_col = top_row[..root_idx].chars().count() as u16 + 2;
        assert_eq!(breadcrumb_hit_at(area, &app, root_col, 0), Some(0));
    }

    #[test]
    fn sticky_total_and_scrollbar_render_when_rows_overflow() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(
            &crate::config::Config::default(),
            crate::tui::app::Scope::Month,
        );
        app.handle_key_for_test(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char('h'),
        ));
        let area = Rect::new(0, 0, 100, 10);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 10)).unwrap();
        terminal.draw(|f| render(f, area, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let pinned_total_row: String = (0..100).map(|x| buf[(x, 8)].symbol()).collect();
        assert!(pinned_total_row.contains("TOTAL"), "{pinned_total_row}");
        assert!(pinned_total_row.contains("100%"), "{pinned_total_row}");
        let has_thumb = (2..8).any(|y| buf[(99, y)].symbol() == "┃");
        assert!(has_thumb, "expected scrollbar thumb when overflowing");
    }

    #[test]
    fn soft_selection_and_full_row_hover_have_no_background_gaps_on_light_theme() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        theme::set_theme(crate::config::TuiTheme::Light);
        let mut app = App::new_sample(
            &crate::config::Config::default(),
            crate::tui::app::Scope::Month,
        );
        app.selected_row = Some(0);
        app.hovered = Some(HoverTarget::TableRow(1));

        let area = Rect::new(0, 0, 110, 16);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 16)).unwrap();
        terminal.draw(|f| render(f, area, &app)).unwrap();
        let buf = terminal.backend().buffer();

        let sel_bg = theme::accent_dim();
        let hov_bg = theme::surface_hover();
        for x in 1..109 {
            assert_eq!(buf[(x, 2)].bg, sel_bg, "selected row cell ({x},2) bg gap");
            assert_eq!(buf[(x, 3)].bg, hov_bg, "hovered row cell ({x},3) bg gap");
        }
        theme::set_theme(crate::config::TuiTheme::Dark);
    }

    #[test]
    fn numeric_columns_are_right_aligned() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let app = App::new_sample(
            &crate::config::Config::default(),
            crate::tui::app::Scope::Month,
        );
        let area = Rect::new(0, 0, 120, 16);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 16)).unwrap();
        terminal.draw(|f| render(f, area, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let hdr: String = (0..120).map(|x| buf[(x, 1)].symbol()).collect();
        let total_byte_idx = hdr.find("Total").unwrap();
        let total_end = hdr[..total_byte_idx].chars().count() + "Total".len();
        // Rightmost character of Total header must sit flush above a non-space digit/unit in row 2.
        let row2: String = (0..120).map(|x| buf[(x, 2)].symbol()).collect();
        assert_ne!(
            row2.chars().nth(total_end - 1),
            Some(' '),
            "Total cell not right-aligned under Total header:\n{hdr}\n{row2}"
        );
    }
}
