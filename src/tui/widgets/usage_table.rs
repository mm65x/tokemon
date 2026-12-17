use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Block, Borders, Cell, Row, Table, TableState};
use ratatui::Frame;

use crate::config::ColumnConfig;
use crate::display;
use crate::render::{format_cache_hit, format_cost, format_tokens_short, CostScale};
use crate::tui::app::{
    compute_cost_delta_pct, compute_tokens_delta_pct, model_compare_key, App, HoverTarget,
};
use crate::tui::diff::RowKey;
use crate::tui::hit::{block_top_title_area, default_hover_style, rect_contains, LineBuilder};
use crate::tui::theme;

/// Clickable view tabs rendered on the top-right border of the usage table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableTab {
    Models,
    History,
    Sessions,
    Profile,
}

/// Clickable / sortable table column identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SortColumn {
    Name,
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
    Cost,
    Delta,
}

impl SortColumn {
    #[must_use]
    pub(crate) const fn default_descending(self) -> bool {
        !matches!(self, Self::Name | Self::Api | Self::Client)
    }

    #[must_use]
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Name => "Model",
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
            Self::Cost => "Cost",
            Self::Delta => "Δ%",
        }
    }
}

const MIN_WIDTH_FOR_VIEW_TABS: u16 = 54;
const MIN_WIDTH_FOR_PROFILE_TAB: u16 = 70;
const MIN_WIDTH_FOR_BACK_BUTTON: u16 = 34;

/// Render the main usage detail table without an inline profile toggle pill.
#[cfg_attr(not(test), allow(dead_code))]
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    render_with_profile_tab(frame, area, app, None);
}

fn render_empty_table_state(frame: &mut Frame, inner: Rect, app: &App) {
    let msg = if app.all_providers_disabled() {
        "All providers disabled — press p to enable".to_string()
    } else if app.applied_filter.is_empty() {
        if app.show_sessions {
            "No sessions found for this period".to_string()
        } else {
            "No usage data found for this period".to_string()
        }
    } else if app.show_sessions {
        format!("No sessions matching \"{}\"", app.applied_filter)
    } else {
        format!("No models matching \"{}\"", app.applied_filter)
    };
    let paragraph = ratatui::widgets::Paragraph::new(ratatui::text::Line::from(Span::styled(
        msg,
        theme::text_dim(),
    )))
    .alignment(Alignment::Center);
    let centered_area = Rect::new(inner.x, inner.y + inner.height / 2, inner.width, 1);
    frame.render_widget(paragraph, centered_area);
}

fn build_table_header(cols: ColumnSet, app: &App) -> Row<'static> {
    let hovered_col = match app.hovered {
        Some(HoverTarget::TableColumn(col)) if !app.show_history => Some(col),
        _ => None,
    };
    let header_cells: Vec<Cell> = cols
        .columns()
        .into_iter()
        .map(|(col, label)| {
            let is_sorted = !app.show_history && app.sort_column == col;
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
            Cell::from(Span::styled(text, style))
        })
        .collect();
    Row::new(header_cells).height(1)
}

/// Render the main usage detail table, optionally showing a clickable `[Profile]` toggle pill
/// (`Some(true)` = inline profile currently visible, `Some(false)` = available but hidden).
pub(crate) fn render_with_profile_tab(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    profile_tab: Option<bool>,
) {
    let scope_label = app.detail_scope_label();
    let title = if let Some(ref breadcrumb) = app.drill_breadcrumb {
        format!(" {breadcrumb} ")
    } else if app.show_sessions {
        format!(" {scope_label} · Sessions ")
    } else if app.show_history {
        format!(" {scope_label} · History ")
    } else if app.show_compare {
        match app.compare_period_label() {
            Some(cmp) => format!(" {scope_label} · {cmp} "),
            None => format!(" {scope_label} "),
        }
    } else {
        format!(" {scope_label} ")
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border())
        .title(Span::styled(title, theme::header()))
        .style(theme::text());

    if app.drill_breadcrumb.is_some() {
        if area.width >= MIN_WIDTH_FOR_BACK_BUTTON {
            let hovered_back = matches!(app.hovered, Some(HoverTarget::TableBack)).then_some(());
            block = block.title_top(
                back_button_builder().into_line(hovered_back.as_ref(), Alignment::Right),
            );
        }
    } else if area.width >= MIN_WIDTH_FOR_VIEW_TABS {
        let show_profile = profile_tab.filter(|_| area.width >= MIN_WIDTH_FOR_PROFILE_TAB);
        let hovered_tab = match app.hovered {
            Some(HoverTarget::TableTab(tab)) => Some(tab),
            _ => None,
        };
        block = block.title_top(
            view_tabs_builder(app, show_profile).into_line(hovered_tab.as_ref(), Alignment::Right),
        );
    }

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 3 || inner.width < 20 {
        return;
    }

    if is_table_empty(app) {
        render_empty_table_state(frame, inner, app);
        return;
    }

    let data_row_count = app.selectable_row_count();
    let row_count = data_row_count.saturating_add(1);
    let offset = (app.scroll_offset as usize).min(row_count.saturating_sub(1));
    let body_height = inner.height.saturating_sub(1) as usize;
    let visible_end = offset.saturating_add(body_height).min(row_count);

    // Omit Δ% when there is no prior period (e.g. All Time) or in Sessions/History views.
    let show_delta_col = app.show_compare
        && !app.show_sessions
        && !app.show_history
        && app.detail_prev_total_cost.is_some();

    let cols = choose_columns_for_compare(
        inner.width as usize,
        app.cached_column_widths,
        &app.config.columns,
        show_delta_col,
    );
    let header = build_table_header(cols, app);

    let data_end = visible_end.min(data_row_count);
    let mut visible_specs = build_visible_row_specs(app, offset, data_end, cols.show_delta);
    if visible_end == row_count && offset < row_count {
        visible_specs.push(build_total_row_spec(app, cols.show_delta));
    }

    let rows: Vec<Row> = visible_specs
        .iter()
        .map(|spec| Row::new(spec.to_cells(cols)).height(1))
        .collect();

    let table = Table::new(rows, cols.widths())
        .header(header)
        .row_highlight_style(theme::text().add_modifier(Modifier::REVERSED));

    let visible_selected = app
        .selected_row
        .filter(|&idx| idx < data_row_count)
        .and_then(|idx| idx.checked_sub(offset))
        .filter(|&rel| rel < visible_specs.len());
    let mut table_state = TableState::default()
        .with_offset(0)
        .with_selected(visible_selected);
    frame.render_stateful_widget(table, inner, &mut table_state);
}

fn back_button_builder() -> LineBuilder<()> {
    let dim = theme::text_dim();
    let mut b = LineBuilder::new();
    b.push_raw(" ", dim);
    b.push_action("[← Back]", dim, default_hover_style(dim), ());
    b.push_raw(" ", dim);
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
    TableRowSpec {
        col0: "TOTAL".to_string(),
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
        unpriced_requests: if app.config.no_cost {
            0
        } else {
            app.detail_total_unpriced
        },
        cost_scale: CostScale::Item,
        base_style: theme::total_row(),
        use_color: false,
        highlight_intensity: 0.0,
        is_total: true,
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

/// Return the rendered column `SortColumn` under `(column, row)` on the table header row.
#[must_use]
pub(crate) fn column_at(area: Rect, app: &App, column: u16, row: u16) -> Option<SortColumn> {
    if app.show_history {
        return None;
    }
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if inner.height < 3 || inner.width < 20 || is_table_empty(app) || row != inner.y {
        return None;
    }
    let show_delta_col =
        app.show_compare && !app.show_sessions && app.detail_prev_total_cost.is_some();
    let cols = choose_columns_for_compare(
        usize::from(inner.width),
        app.cached_column_widths,
        &app.config.columns,
        show_delta_col,
    );
    let header_rect = Rect::new(inner.x, inner.y, inner.width, 1);
    let rects = Layout::horizontal(cols.widths())
        .spacing(1)
        .split(header_rect);
    cols.columns()
        .into_iter()
        .zip(rects.iter())
        .find_map(|((sort_col, _), &col_rect)| {
            rect_contains(col_rect, column, row).then_some(sort_col)
        })
}

/// Return the 0-based data-row index under `(column, row)`, accounting for
/// header and scroll offset. Excludes the trailing `TOTAL` row.
#[must_use]
pub(crate) fn data_row_at(area: Rect, app: &App, column: u16, row: u16) -> Option<usize> {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if inner.height < 3
        || inner.width < 20
        || is_table_empty(app)
        || column < inner.x
        || column >= inner.x.saturating_add(inner.width)
    {
        return None;
    }
    let idx = body_row_index(inner, app.scroll_offset, row)?;
    (idx < app.selectable_row_count()).then_some(idx)
}

/// Return the 0-based interactive data-row index under a terminal coordinate,
/// accounting for the table header and current scroll offset. Works across
/// Models, Sessions, and History (both period header and model sub-rows),
/// excluding the trailing `TOTAL` row.
#[must_use]
pub(crate) fn row_at(area: Rect, app: &App, column: u16, row: u16) -> Option<usize> {
    data_row_at(area, app, column, row)
}

fn body_row_index(inner: Rect, scroll_offset: u16, row: u16) -> Option<usize> {
    (row >= inner.y.saturating_add(1) && row < inner.y.saturating_add(inner.height)).then(|| {
        scroll_offset.saturating_add(row.saturating_sub(inner.y).saturating_sub(1)) as usize
    })
}

fn build_visible_row_specs(
    app: &App,
    start: usize,
    end: usize,
    show_delta: bool,
) -> Vec<TableRowSpec> {
    if start >= end {
        return Vec::new();
    }
    if app.show_sessions && !app.detail_sessions.is_empty() {
        build_visible_session_row_specs(app, start, end)
    } else if app.show_history && !app.history_summaries.is_empty() {
        build_visible_history_row_specs(app, start, end)
    } else {
        build_visible_model_row_specs(app, start, end, show_delta)
    }
}

fn build_visible_session_row_specs(app: &App, start: usize, end: usize) -> Vec<TableRowSpec> {
    let end = end.min(app.detail_sessions.len());
    (start..end)
        .map(|idx| {
            let sess = &app.detail_sessions[idx];
            let hovered = matches!(app.hovered, Some(HoverTarget::TableRow(row)) if row == idx);
            let base_style = if hovered {
                theme::text().bg(theme::surface_hover())
            } else {
                theme::text()
            };
            let raw_model = sess.effective_raw_dominant_model();
            let client_label = if sess.raw_client.is_empty() {
                sess.client.clone()
            } else {
                display::display_client(&sess.raw_client).into_owned()
            };
            TableRowSpec {
                col0: format!(
                    "{} · {} ({})",
                    sess.date.format("%m-%d"),
                    sess.session_id,
                    display::display_model(raw_model)
                ),
                col1: super::api_provider_label(raw_model).to_string(),
                col2: client_label,
                requests: 0,
                input: sess.input_tokens,
                output: sess.output_tokens,
                cache_read: sess.cache_read_tokens,
                cache_write: sess.cache_creation_tokens,
                thinking: sess.thinking_tokens,
                total: sess.total_tokens,
                cost: sess.cost,
                unpriced_requests: 0,
                cost_scale: CostScale::Item,
                base_style,
                use_color: false,
                highlight_intensity: 0.0,
                is_total: false,
                delta: None,
            }
        })
        .collect()
}

fn build_visible_history_row_specs(app: &App, start: usize, end: usize) -> Vec<TableRowSpec> {
    let mut specs = Vec::with_capacity(end.saturating_sub(start));
    let today = crate::timestamp::today_in(app.config.timezone);
    let mut cursor = 0usize;
    for summary in &app.history_summaries {
        let block_len = 1usize.saturating_add(summary.models.len());
        let block_end = cursor.saturating_add(block_len);
        if block_end <= start {
            cursor = block_end;
            continue;
        }
        if cursor >= end {
            break;
        }

        let is_weekly = app.history_uses_weekly();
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
            specs.push(build_history_period_spec(
                app,
                summary,
                cursor,
                period_scale,
                is_current,
            ));
        }
        cursor = cursor.saturating_add(1);

        for mu in &summary.models {
            if cursor >= end {
                break;
            }
            if cursor >= start {
                specs.push(build_history_model_spec(app, mu, cursor, is_current));
            }
            cursor = cursor.saturating_add(1);
        }
    }
    specs
}

fn build_history_period_spec(
    app: &App,
    summary: &crate::types::PeriodSummary,
    row_idx: usize,
    period_scale: CostScale,
    is_current: bool,
) -> TableRowSpec {
    let total =
        summary.total_input + summary.total_output + summary.total_cache() + summary.total_thinking;
    let hovered = matches!(app.hovered, Some(HoverTarget::TableRow(row)) if row == row_idx);
    let period_style = if hovered {
        theme::text_bold().bg(theme::surface_hover())
    } else {
        theme::text_bold()
    };
    TableRowSpec {
        col0: summary.label.clone(),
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
        unpriced_requests: if app.config.no_cost {
            0
        } else {
            summary.unpriced_requests
        },
        cost_scale: period_scale,
        base_style: period_style,
        use_color: is_current,
        highlight_intensity: 0.0,
        is_total: false,
        delta: None,
    }
}

fn build_history_model_spec(
    app: &App,
    mu: &crate::types::ModelUsage,
    row_idx: usize,
    is_current: bool,
) -> TableRowSpec {
    let intensity = if is_current {
        app.highlight_intensity(&RowKey::from(mu))
    } else {
        0.0
    };
    let (name_col, api_col, client_col) = model_columns(app.group_by, mu, "  ");
    let hovered = matches!(app.hovered, Some(HoverTarget::TableRow(row)) if row == row_idx);
    let sub_style = if hovered {
        theme::text().bg(theme::surface_hover())
    } else {
        theme::text()
    };
    TableRowSpec {
        col0: name_col,
        col1: api_col,
        col2: client_col,
        requests: mu.request_count,
        input: mu.input_tokens,
        output: mu.output_tokens,
        cache_read: mu.cache_read_tokens,
        cache_write: mu.cache_creation_tokens,
        thinking: mu.thinking_tokens,
        total: mu.total_tokens(),
        cost: mu.cost_usd,
        unpriced_requests: if app.config.no_cost {
            0
        } else {
            mu.unpriced_requests
        },
        cost_scale: CostScale::Item,
        base_style: sub_style,
        use_color: is_current,
        highlight_intensity: intensity,
        is_total: false,
        delta: None,
    }
}

fn build_visible_model_row_specs(
    app: &App,
    start: usize,
    end: usize,
    show_delta: bool,
) -> Vec<TableRowSpec> {
    let end = end.min(app.detail_models.len());
    let has_prev = app.detail_prev_total_cost.is_some();
    (start..end)
        .map(|idx| {
            let mu = &app.detail_models[idx];
            let total = mu.total_tokens();
            let (name_col, api_col, client_col) = model_columns(app.group_by, mu, "");
            let row_key = RowKey::from(mu);
            let intensity = app.highlight_intensity(&row_key);
            let hovered = matches!(app.hovered, Some(HoverTarget::TableRow(row)) if row == idx);
            let row_style = if hovered {
                theme::text().bg(theme::surface_hover())
            } else {
                theme::text()
            };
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
            TableRowSpec {
                col0: name_col,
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
                unpriced_requests: if app.config.no_cost {
                    0
                } else {
                    mu.unpriced_requests
                },
                cost_scale: app.detail_cost_scale(),
                base_style: row_style,
                use_color: true,
                highlight_intensity: intensity,
                is_total: false,
                delta,
            }
        })
        .collect()
}

fn model_columns(
    group_by: crate::types::GroupBy,
    mu: &crate::types::ModelUsage,
    prefix: &str,
) -> (String, String, String) {
    let api_label = if mu.model.is_empty() && mu.raw_model.is_empty() {
        String::new()
    } else {
        super::api_provider_label(mu.effective_raw_model()).to_string()
    };
    match group_by {
        crate::types::GroupBy::Model => (
            format!("{prefix}{}", display::display_model(&mu.model)),
            api_label,
            String::new(),
        ),
        crate::types::GroupBy::ModelClient => (
            format!("{prefix}{}", display::display_model(&mu.model)),
            api_label,
            display::display_client(&mu.provider).into_owned(),
        ),
        crate::types::GroupBy::Client => (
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
    cost_scale: CostScale,
    base_style: Style,
    use_color: bool,
    highlight_intensity: f64,
    is_total: bool,
    delta: Option<DeltaCell>,
}

impl TableRowSpec {
    fn to_cells(&self, cols: ColumnSet) -> Vec<Cell<'static>> {
        if self.is_total {
            cols.build_total_row(
                self.requests,
                self.input,
                self.output,
                self.cache_read,
                self.cache_write,
                self.thinking,
                self.total,
                self.cost,
                self.unpriced_requests,
                self.delta.as_ref(),
            )
        } else {
            cols.build_row(
                &self.col0,
                &self.col1,
                &self.col2,
                self.requests,
                self.input,
                self.output,
                self.cache_read,
                self.cache_write,
                self.thinking,
                self.total,
                self.cost,
                self.unpriced_requests,
                self.cost_scale,
                self.base_style,
                self.use_color,
                self.highlight_intensity,
                self.delta.as_ref(),
            )
        }
    }
}

fn display_width(s: &str) -> usize {
    Span::raw(s).width()
}

/// Natural column widths derived from headers and formatted cell contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ColumnWidths {
    model_min: usize,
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
    cost: usize,
}

impl Default for ColumnWidths {
    fn default() -> Self {
        Self {
            model_min: 12,
            api: display_width("API"),
            client: display_width("Client"),
            requests: display_width("Reqs"),
            input_raw: display_width("Input"),
            input_no_read: display_width("Input"),
            input_no_write: display_width("Input"),
            input_folded: display_width("Input"),
            output_raw: display_width("Output"),
            output_folded: display_width("Output"),
            cache_read: display_width("C.Read"),
            cache_write: display_width("C.Write"),
            cache_hit: display_width("Cache%"),
            thinking: display_width("Think"),
            total: display_width("Total"),
            cost: display_width("Cost"),
        }
    }
}

impl ColumnWidths {
    /// Legacy fixed defaults preserving existing column breakpoints.
    #[cfg(test)]
    #[must_use]
    const fn legacy_default() -> Self {
        Self {
            model_min: 12,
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
            cost: 10,
        }
    }

    /// Precompute natural column widths over ALL rows in the active table view,
    /// including the trailing `TOTAL` row, so column widths never jump while
    /// scrolling and rendering stays O(visible_rows).
    #[must_use]
    pub(crate) fn from_app(app: &App) -> Self {
        let mut w = Self::default();
        if app.show_sessions && !app.detail_sessions.is_empty() {
            for sess in &app.detail_sessions {
                let api = super::api_provider_label(sess.effective_raw_dominant_model());
                let client = if sess.raw_client.is_empty() {
                    std::borrow::Cow::Borrowed(sess.client.as_str())
                } else {
                    display::display_client(&sess.raw_client)
                };
                w.update_row(
                    api,
                    client.as_ref(),
                    0,
                    sess.input_tokens,
                    sess.output_tokens,
                    sess.cache_read_tokens,
                    sess.cache_creation_tokens,
                    sess.thinking_tokens,
                    sess.total_tokens,
                    sess.cost,
                    false,
                );
            }
        } else if app.show_history && !app.history_summaries.is_empty() {
            for summary in &app.history_summaries {
                let total = summary.total_input
                    + summary.total_output
                    + summary.total_cache()
                    + summary.total_thinking;
                w.update_row(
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
                    false,
                );
                for mu in &summary.models {
                    let (_, api_col, client_col) = model_columns(app.group_by, mu, "");
                    w.update_row(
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
                        false,
                    );
                }
            }
        } else {
            for mu in &app.detail_models {
                let (_, api_col, client_col) = model_columns(app.group_by, mu, "");
                w.update_row(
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
                    false,
                );
            }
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
            true,
        );
        if !app.show_history {
            w.reserve_sort_arrow(app.sort_column);
        }
        w
    }

    fn reserve_sort_arrow(&mut self, col: SortColumn) {
        let need = display_width(col.label()).saturating_add(1);
        match col {
            SortColumn::Name | SortColumn::Delta => {}
            SortColumn::Api => self.api = self.api.max(need),
            SortColumn::Client => self.client = self.client.max(need),
            SortColumn::Requests => self.requests = self.requests.max(need),
            SortColumn::Input => {
                self.input_raw = self.input_raw.max(need);
                self.input_no_read = self.input_no_read.max(need);
                self.input_no_write = self.input_no_write.max(need);
                self.input_folded = self.input_folded.max(need);
            }
            SortColumn::Output => {
                self.output_raw = self.output_raw.max(need);
                self.output_folded = self.output_folded.max(need);
            }
            SortColumn::CacheRead => self.cache_read = self.cache_read.max(need),
            SortColumn::CacheWrite => self.cache_write = self.cache_write.max(need),
            SortColumn::CacheHit => self.cache_hit = self.cache_hit.max(need),
            SortColumn::Thinking => self.thinking = self.thinking.max(need),
            SortColumn::Total => self.total = self.total.max(need),
            SortColumn::Cost => self.cost = self.cost.max(need),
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
        self.cost = self.cost.max(display_width(&format_cost(cost)));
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

/// Which columns to display, based on available width.
#[derive(Debug, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)]
struct ColumnSet {
    show_api: bool,
    show_client: bool,
    show_input: bool,
    show_output: bool,
    show_cache_read: bool,
    show_cache_write: bool,
    show_cache_hit: bool,
    show_thinking: bool,
    show_requests: bool,
    show_total: bool,
    show_cost: bool,
    show_delta: bool,
    widths: ColumnWidths,
}

#[derive(Debug, Clone, Copy)]
enum AdmissionStep {
    Requests,
    InputOutput,
    Api,
    Client,
    CacheHit,
    CacheReadWrite,
    Thinking,
}

impl ColumnSet {
    #[must_use]
    fn base(
        mut widths: ColumnWidths,
        available_width: usize,
        cfg: &ColumnConfig,
        want_delta: bool,
    ) -> Self {
        let show_total = cfg.total_tokens;
        let show_cost = cfg.cost;
        let show_delta = want_delta && available_width >= 40;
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
        if widths.model_min.saturating_add(base_other) > available_width {
            widths.model_min = available_width
                .saturating_sub(base_other)
                .clamp(5, widths.model_min);
        }
        Self {
            show_api: false,
            show_client: false,
            show_input: false,
            show_output: false,
            show_cache_read: false,
            show_cache_write: false,
            show_cache_hit: false,
            show_thinking: false,
            show_requests: false,
            show_total,
            show_cost,
            show_delta,
            widths,
        }
    }

    #[must_use]
    const fn with_step_masked(mut self, step: AdmissionStep, cfg: &ColumnConfig) -> Option<Self> {
        match step {
            AdmissionStep::Requests => {
                if !cfg.requests {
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
            AdmissionStep::Api => {
                if !cfg.api_provider {
                    return None;
                }
                self.show_api = true;
            }
            AdmissionStep::Client => {
                if !cfg.client {
                    return None;
                }
                self.show_client = true;
            }
            AdmissionStep::CacheHit => {
                if !cfg.cache_hit {
                    return None;
                }
                self.show_cache_hit = true;
            }
            AdmissionStep::CacheReadWrite => {
                if !cfg.cache_read && !cfg.cache_write {
                    return None;
                }
                self.show_cache_read = cfg.cache_read;
                self.show_cache_write = cfg.cache_write;
            }
            AdmissionStep::Thinking => {
                if !cfg.thinking {
                    return None;
                }
                self.show_thinking = true;
            }
        }
        Some(self)
    }

    #[must_use]
    fn min_total_width(self) -> usize {
        let widths = self.widths();
        let col_sum: usize = widths
            .iter()
            .map(|c| match *c {
                Constraint::Length(n) | Constraint::Min(n) => usize::from(n),
                _ => 0,
            })
            .sum();
        col_sum.saturating_add(widths.len().saturating_sub(1))
    }

    /// Input and Output values as displayed.
    ///
    /// A token class whose own column is not visible is folded into the
    /// nearest visible column instead of disappearing: cache reads and writes
    /// into Input, thinking into Output. This keeps every visible token column
    /// adding up to Total whatever the window width or column toggles. When
    /// the cache or thinking columns are shown, the classes stay split.
    ///
    /// The cache-hit percentage must keep using the raw input count.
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
    fn columns(self) -> Vec<(SortColumn, &'static str)> {
        let mut h = vec![(SortColumn::Name, SortColumn::Name.label())];
        if self.show_api {
            h.push((SortColumn::Api, SortColumn::Api.label()));
        }
        if self.show_client {
            h.push((SortColumn::Client, SortColumn::Client.label()));
        }
        if self.show_requests {
            h.push((SortColumn::Requests, SortColumn::Requests.label()));
        }
        if self.show_input {
            h.push((SortColumn::Input, SortColumn::Input.label()));
        }
        if self.show_output {
            h.push((SortColumn::Output, SortColumn::Output.label()));
        }
        if self.show_cache_read {
            h.push((SortColumn::CacheRead, SortColumn::CacheRead.label()));
        }
        if self.show_cache_write {
            h.push((SortColumn::CacheWrite, SortColumn::CacheWrite.label()));
        }
        if self.show_cache_hit {
            h.push((SortColumn::CacheHit, SortColumn::CacheHit.label()));
        }
        if self.show_thinking {
            h.push((SortColumn::Thinking, SortColumn::Thinking.label()));
        }
        if self.show_total {
            h.push((SortColumn::Total, SortColumn::Total.label()));
        }
        if self.show_cost {
            h.push((SortColumn::Cost, SortColumn::Cost.label()));
        }
        if self.show_delta {
            h.push((SortColumn::Delta, SortColumn::Delta.label()));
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
    fn widths(self) -> Vec<Constraint> {
        let cw = self.widths;
        let to_u16 = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
        let mut w: Vec<Constraint> = vec![Constraint::Min(to_u16(cw.model_min))];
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
        if self.show_total {
            w.push(Constraint::Length(to_u16(cw.total)));
        }
        if self.show_cost {
            w.push(Constraint::Length(to_u16(cw.cost)));
        }
        if self.show_delta {
            w.push(Constraint::Length(7));
        }
        w
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn build_row(
        self,
        col0: &str,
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
        cost_scale: CostScale,
        base_style: Style,
        use_color: bool,
        highlight_intensity: f64,
        delta: Option<&DeltaCell>,
    ) -> Vec<Cell<'static>> {
        let mut cells: Vec<Cell> = Vec::new();

        // Name / label columns — apply bold when highlighted, but not green
        let name_style = if highlight_intensity > 0.4 {
            base_style.add_modifier(Modifier::BOLD)
        } else {
            base_style
        };

        cells.push(Cell::from(Span::styled(col0.to_string(), name_style)));

        if self.show_api {
            cells.push(Cell::from(Span::styled(col1.to_string(), name_style)));
        }
        if self.show_client {
            cells.push(Cell::from(Span::styled(col2.to_string(), name_style)));
        }

        // Requests column
        if self.show_requests {
            let s = if requests > 0 {
                format_tokens_short(requests)
            } else {
                String::new()
            };
            let style = apply_highlight(base_style, highlight_intensity);
            cells.push(Cell::from(Span::styled(s, style)));
        }

        // Token and cost columns get the green highlight effect
        let (shown_input, shown_output) =
            self.folded_in_out(input, output, cache_read, cache_write, thinking);
        if self.show_input {
            let s = format_tokens_short(shown_input);
            let normal_style = if use_color {
                base_style.fg(theme::tokens_color(shown_input))
            } else {
                base_style
            };
            let style = apply_highlight(normal_style, highlight_intensity);
            cells.push(Cell::from(Span::styled(s, style)));
        }
        if self.show_output {
            let s = format_tokens_short(shown_output);
            let normal_style = if use_color {
                base_style.fg(theme::tokens_color(shown_output))
            } else {
                base_style
            };
            let style = apply_highlight(normal_style, highlight_intensity);
            cells.push(Cell::from(Span::styled(s, style)));
        }

        if self.show_cache_read {
            let s = format_tokens_short(cache_read);
            let normal_style = if use_color {
                base_style.fg(theme::tokens_color(cache_read))
            } else {
                base_style
            };
            let style = apply_highlight(normal_style, highlight_intensity);
            cells.push(Cell::from(Span::styled(s, style)));
        }
        if self.show_cache_write {
            let s = format_tokens_short(cache_write);
            let normal_style = if use_color {
                base_style.fg(theme::tokens_color(cache_write))
            } else {
                base_style
            };
            let style = apply_highlight(normal_style, highlight_intensity);
            cells.push(Cell::from(Span::styled(s, style)));
        }
        if self.show_cache_hit {
            let s = format_cache_hit(input, cache_read, cache_write);
            let style = apply_highlight(base_style, highlight_intensity);
            cells.push(Cell::from(Span::styled(s, style)));
        }
        if self.show_thinking {
            let s = format_tokens_short(thinking);
            let normal_style = if use_color {
                base_style.fg(theme::tokens_color(thinking))
            } else {
                base_style
            };
            let style = apply_highlight(normal_style, highlight_intensity);
            cells.push(Cell::from(Span::styled(s, style)));
        }

        if self.show_total {
            let total_s = format_tokens_short(total);
            let normal_total = if use_color {
                base_style.fg(theme::tokens_color(total))
            } else {
                base_style
            };
            let total_style = apply_highlight(normal_total, highlight_intensity);
            cells.push(Cell::from(Span::styled(total_s, total_style)));
        }

        if self.show_cost {
            cells.push(build_cost_cell(
                cost,
                unpriced_requests,
                cost_scale,
                base_style,
                use_color,
                highlight_intensity,
            ));
        }

        if self.show_delta {
            let (text, fg) = delta.map_or(("—", theme::dim()), |d| (d.text.as_str(), d.color));
            let delta_style = if use_color {
                base_style.fg(fg)
            } else {
                base_style
            };
            cells.push(Cell::from(Span::styled(text.to_string(), delta_style)));
        }

        cells
    }

    #[allow(clippy::too_many_arguments)]
    fn build_total_row(
        self,
        total_requests: u64,
        total_input: u64,
        total_output: u64,
        total_cache_read: u64,
        total_cache_write: u64,
        total_thinking: u64,
        total_tokens: u64,
        total_cost: f64,
        total_unpriced: u64,
        total_delta: Option<&DeltaCell>,
    ) -> Vec<Cell<'static>> {
        let style = theme::total_row();
        let mut cells: Vec<Cell> = vec![Cell::from(Span::styled("TOTAL", style))];
        if self.show_api {
            cells.push(Cell::from(Span::styled("", style)));
        }
        if self.show_client {
            cells.push(Cell::from(Span::styled("", style)));
        }
        if self.show_requests {
            cells.push(Cell::from(Span::styled(
                format_tokens_short(total_requests),
                style,
            )));
        }
        let (shown_input, shown_output) = self.folded_in_out(
            total_input,
            total_output,
            total_cache_read,
            total_cache_write,
            total_thinking,
        );
        if self.show_input {
            cells.push(Cell::from(Span::styled(
                format_tokens_short(shown_input),
                style,
            )));
        }
        if self.show_output {
            cells.push(Cell::from(Span::styled(
                format_tokens_short(shown_output),
                style,
            )));
        }
        if self.show_cache_read {
            cells.push(Cell::from(Span::styled(
                format_tokens_short(total_cache_read),
                style,
            )));
        }
        if self.show_cache_write {
            cells.push(Cell::from(Span::styled(
                format_tokens_short(total_cache_write),
                style,
            )));
        }
        if self.show_cache_hit {
            cells.push(Cell::from(Span::styled(
                format_cache_hit(total_input, total_cache_read, total_cache_write),
                style,
            )));
        }
        if self.show_thinking {
            cells.push(Cell::from(Span::styled(
                format_tokens_short(total_thinking),
                style,
            )));
        }
        if self.show_total {
            cells.push(Cell::from(Span::styled(
                format_tokens_short(total_tokens),
                style,
            )));
        }
        if self.show_cost {
            let cost_s = if total_unpriced > 0 && total_cost == 0.0 {
                "—".to_string()
            } else {
                format_cost(total_cost)
            };
            cells.push(Cell::from(Span::styled(cost_s, style)));
        }
        if self.show_delta {
            let (text, fg) =
                total_delta.map_or(("—", theme::dim()), |d| (d.text.as_str(), d.color));
            cells.push(Cell::from(Span::styled(text.to_string(), style.fg(fg))));
        }
        cells
    }
}

fn build_cost_cell(
    cost: f64,
    unpriced_requests: u64,
    cost_scale: CostScale,
    base_style: Style,
    use_color: bool,
    highlight_intensity: f64,
) -> Cell<'static> {
    let (cost_s, normal_cost) = if unpriced_requests > 0 && cost == 0.0 {
        (
            "—".to_string(),
            if use_color {
                theme::text_dim()
            } else {
                base_style
            },
        )
    } else {
        let s = format_cost(cost);
        let style = if use_color {
            base_style.fg(theme::cost_color_for(cost, cost_scale))
        } else {
            base_style
        };
        (s, style)
    };
    let cost_style = apply_highlight(normal_cost, highlight_intensity);
    Cell::from(Span::styled(cost_s, cost_style))
}

/// Choose which columns to display using dynamic natural column widths,
/// config-masked admission (so disabled columns never consume width budget),
/// atomic pair admission, and optional Compare `Δ%` column.
#[must_use]
fn choose_columns_for_compare(
    width: usize,
    natural_widths: ColumnWidths,
    cfg: &ColumnConfig,
    show_delta: bool,
) -> ColumnSet {
    let mut cols = ColumnSet::base(natural_widths, width, cfg, show_delta);
    for step in [
        AdmissionStep::Requests,
        AdmissionStep::InputOutput,
        AdmissionStep::Api,
        AdmissionStep::Client,
        AdmissionStep::CacheHit,
        AdmissionStep::CacheReadWrite,
        AdmissionStep::Thinking,
    ] {
        let Some(candidate) = cols.with_step_masked(step, cfg) else {
            continue;
        };
        if candidate.min_total_width() <= width {
            cols = candidate;
        } else {
            break;
        }
    }
    cols
}

#[cfg(test)]
#[must_use]
fn choose_columns_with_compare(width: usize, show_compare: bool) -> ColumnSet {
    choose_columns_for_compare(
        width,
        ColumnWidths::legacy_default(),
        &ColumnConfig::default(),
        show_compare,
    )
}

/// Choose which columns to display using dynamic natural column widths,
/// config-masked admission (so disabled columns never consume width budget),
/// and atomic pair admission.
#[cfg(test)]
#[must_use]
fn choose_columns_for(width: usize, natural_widths: ColumnWidths, cfg: &ColumnConfig) -> ColumnSet {
    choose_columns_for_compare(width, natural_widths, cfg, false)
}

/// Choose which columns to display based on terminal width using legacy defaults.
#[cfg(test)]
#[must_use]
fn choose_columns_with_config(width: usize, cfg: &ColumnConfig) -> ColumnSet {
    choose_columns_for(width, ColumnWidths::legacy_default(), cfg)
}

/// Choose which columns to display based on terminal width using legacy defaults and all columns enabled.
#[cfg(test)]
#[must_use]
fn choose_columns(width: usize) -> ColumnSet {
    choose_columns_with_config(width, &ColumnConfig::default())
}

/// Apply the highlight effect to a cell style based on intensity.
/// Returns the original style if intensity is 0.
fn apply_highlight(normal: Style, intensity: f64) -> Style {
    if intensity <= 0.0 {
        return normal;
    }
    // Extract the foreground colour from the normal style, defaulting to fg()
    let normal_fg = normal.fg.unwrap_or_else(theme::fg);
    theme::highlight_cell(intensity, normal_fg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_row_index_skips_header_and_applies_scroll() {
        let inner = Rect::new(2, 4, 40, 8);

        assert_eq!(body_row_index(inner, 3, 4), None);
        assert_eq!(body_row_index(inner, 3, 5), Some(3));
        assert_eq!(body_row_index(inner, 3, 11), Some(9));
        assert_eq!(body_row_index(inner, 3, 12), None);
    }

    #[test]
    fn masks_metric_columns_with_persisted_visibility() {
        let mut config = ColumnConfig::default();
        config.requests = false;
        config.total_tokens = false;
        config.cost = false;

        // Disabling Reqs, Total, and Cost frees width budget so C.Read, C.Write, and Think fit at 100 cols.
        let columns = choose_columns_with_config(100, &config);

        assert_eq!(
            columns.headers(),
            ["Model", "API", "Client", "Input", "Output", "C.Read", "C.Write", "Cache%", "Think"]
        );
        assert_eq!(columns.headers().len(), columns.widths().len());
        assert!(columns.min_total_width() <= 100);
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
        let cols_masked = choose_columns_with_config(85, &masked);
        assert!(cols_masked.show_cache_read);
        assert!(cols_masked.show_cache_write);
        assert!(cols_masked.show_thinking);
        assert!(cols_masked.min_total_width() <= 85);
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
    fn row_and_total_cells_match_visible_headers() {
        let mut config = ColumnConfig::default();
        config.total_tokens = false;
        let columns = choose_columns_with_config(100, &config);

        let row = columns.build_row(
            "model",
            "api",
            "client",
            1,
            2,
            3,
            0,
            0,
            0,
            5,
            0.1,
            0,
            CostScale::Item,
            Style::default(),
            false,
            0.0,
            None,
        );
        let total = columns.build_total_row(1, 2, 3, 0, 0, 0, 5, 0.1, 0, None);

        assert_eq!(row.len(), columns.headers().len());
        assert_eq!(total.len(), columns.headers().len());
    }

    #[test]
    fn wide_layout_shows_cache_and_thinking_columns() {
        let config = ColumnConfig::default();
        let columns = choose_columns_with_config(120, &config);

        assert_eq!(
            columns.headers(),
            [
                "Model", "API", "Client", "Reqs", "Input", "Output", "C.Read", "C.Write", "Cache%",
                "Think", "Total", "Cost"
            ]
        );
        assert_eq!(columns.headers().len(), columns.widths().len());
    }

    #[test]
    fn medium_layout_hides_cache_and_thinking_columns() {
        let config = ColumnConfig::default();
        let columns = choose_columns_with_config(90, &config);

        assert_eq!(
            columns.headers(),
            ["Model", "API", "Client", "Reqs", "Input", "Output", "Total", "Cost"]
        );
    }

    #[test]
    fn hidden_cache_and_thinking_fold_into_input_and_output() {
        let config = ColumnConfig::default();

        // Narrow: no cache or thinking columns, so everything folds.
        let narrow = choose_columns_with_config(90, &config);
        assert_eq!(narrow.folded_in_out(100, 20, 300, 40, 5), (440, 25));

        // Wide: cache and thinking have their own columns, so nothing folds.
        let wide = choose_columns_with_config(120, &config);
        assert_eq!(wide.folded_in_out(100, 20, 300, 40, 5), (100, 20));

        // Only the hidden class folds: cache writes hidden, reads still shown.
        let partial = ColumnConfig {
            cache_write: false,
            ..ColumnConfig::default()
        };
        let partial = choose_columns_with_config(120, &partial);
        assert_eq!(partial.folded_in_out(100, 20, 300, 40, 5), (140, 20));
    }

    #[test]
    fn choose_columns_fits_within_available_width() {
        for width in 32..=140 {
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

        for width in 20..=140 {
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
                assert_eq!(
                    visible, total,
                    "width {width}, toggles {toggles:#07b}: visible columns must add up to Total"
                );
            }
        }
    }

    #[test]
    fn atomic_pairs_and_wide_values_never_clip_across_widths() {
        use ratatui::buffer::Buffer;
        use ratatui::widgets::Widget;

        let wide_row = TableRowSpec {
            col0: "opus-4-6".to_string(),
            col1: "Vertex AI".to_string(),
            col2: "GitHub Copilot".to_string(),
            requests: 1_250_000,
            input: 250_000_000_000,      // "250.0B"
            output: 50_000_000_000,      // "50.0B"
            cache_read: 900_000_000_000, // "900.0B"
            cache_write: 50_000_000_000, // "50.0B"
            thinking: 12_000_000_000,    // "12.0B"
            total: 1_262_000_000_000,    // "1262.0B" (7 chars; folded input = "1200.0B")
            cost: 123_456_789.0,         // "$123456789" (10 chars)
            unpriced_requests: 0,
            cost_scale: CostScale::Item,
            base_style: Style::default(),
            use_color: false,
            highlight_intensity: 0.0,
            is_total: false,
            delta: None,
        };
        let huge_cost_row = TableRowSpec {
            total: 125_000_000_000_000, // "125000.0B" (9 chars)
            cost: 1_234_567_890.0,      // "$1234567890" (11 chars)
            ..wide_row.clone()
        };

        let natural = ColumnWidths::from_rows(&[wide_row.clone(), huge_cost_row]);
        assert_eq!(natural.total, 9);
        assert_eq!(natural.cost, 11);

        let all_cols = ColumnConfig::default();
        // Verify pairs are always admitted/dropped atomically and fit within 32..=140.
        for width in 32..=140 {
            let cols = choose_columns_for(width, natural, &all_cols);
            assert_eq!(
                cols.show_input, cols.show_output,
                "width {width}: Input and Output must be admitted/dropped atomically"
            );
            assert_eq!(
                cols.show_cache_read, cols.show_cache_write,
                "width {width}: C.Read and C.Write must be admitted/dropped atomically"
            );
            assert!(
                cols.min_total_width() <= width,
                "width {width}: min_total_width {} exceeds {width}",
                cols.min_total_width()
            );

            // Verify token conservation with dynamic widths too.
            if cols.show_input && cols.show_output {
                let (shown_in, shown_out) = cols.folded_in_out(
                    wide_row.input,
                    wide_row.output,
                    wide_row.cache_read,
                    wide_row.cache_write,
                    wide_row.thinking,
                );
                let sum = shown_in
                    + shown_out
                    + if cols.show_cache_read {
                        wide_row.cache_read
                    } else {
                        0
                    }
                    + if cols.show_cache_write {
                        wide_row.cache_write
                    } else {
                        0
                    }
                    + if cols.show_thinking {
                        wide_row.thinking
                    } else {
                        0
                    };
                assert_eq!(sum, wide_row.total);
            }
        }

        // Render wide values at both narrow (36) and wide (130) widths and verify full value renders.
        for width in [36_u16, 130_u16] {
            let cols = choose_columns_for(usize::from(width), natural, &all_cols);
            let header = Row::new(cols.headers().into_iter().map(Cell::from));
            let row = Row::new(wide_row.to_cells(cols));
            let area = Rect::new(0, 0, width, 2);
            let mut buf = Buffer::empty(area);
            let table = Table::new([row], cols.widths()).header(header);
            Widget::render(table, area, &mut buf);
            let rendered: String = (0..area.width)
                .map(|x| buf[(x, 1)].symbol())
                .collect::<String>();
            assert!(
                rendered.contains("$123456789"),
                "width {width}: cost clipped in `{rendered}`"
            );
            assert!(
                rendered.contains("1262.0B"),
                "width {width}: total clipped in `{rendered}`"
            );
        }
    }

    #[test]
    fn custom_wide_dollar_width_prevents_mid_value_clipping() {
        let wide_widths = ColumnWidths {
            cost: "$12,345.67".len(),
            total: "123456.7B".len(),
            ..ColumnWidths::legacy_default()
        };
        let cols = choose_columns_for(120, wide_widths, &ColumnConfig::default());
        let cost_constraint = cols.widths().pop().expect("cost constraint");
        assert_eq!(cost_constraint, Constraint::Length(10));
        assert!(cols.min_total_width() <= 120);
    }

    #[test]
    fn column_widths_use_unicode_display_width() {
        // Two CJK characters have char count 2, but terminal display width 4.
        let row = TableRowSpec {
            col0: "model".to_string(),
            col1: "東京API".to_string(), // 2*2 + 3 = 7 display cols (5 chars)
            col2: "日本語クライアント".to_string(), // 9*2 = 18 display cols (9 chars)
            requests: 1,
            input: 10,
            output: 5,
            cache_read: 0,
            cache_write: 0,
            thinking: 0,
            total: 15,
            cost: 0.01,
            unpriced_requests: 0,
            cost_scale: CostScale::Item,
            base_style: Style::default(),
            use_color: false,
            highlight_intensity: 0.0,
            is_total: false,
            delta: None,
        };
        let widths = ColumnWidths::from_rows(&[row]);
        assert_eq!(widths.api, 7);
        assert_eq!(widths.client, 18);
    }

    #[test]
    fn sessions_view_renders_inferred_api_provider_and_supports_row_hover() {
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
        // Hover over first session row works.
        assert_eq!(row_at(area, &app, 5, 2), Some(0));

        // Render and verify API providers ("Anthropic" and "Vertex AI") appear in Sessions view!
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
        assert!(
            all_text.contains("Anthropic"),
            "Sessions view must display Anthropic API provider:\n{all_text}"
        );
        assert!(
            all_text.contains("Vertex AI"),
            "Sessions view must display Vertex AI API provider:\n{all_text}"
        );
    }

    #[test]
    fn history_period_rows_support_hover_targeting() {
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
        // Row 0 is the first History period header row; row 1 is its first indented model sub-row.
        assert_eq!(row_at(area, &app, 5, 2), Some(0));
        assert_eq!(row_at(area, &app, 5, 3), Some(1));
    }

    #[test]
    fn cache_hit_percentage_uses_raw_input_not_folded_input() {
        use ratatui::buffer::Buffer;
        use ratatui::widgets::Widget;

        // Width 100 shows Input, Output and Cache% but not C.Read, C.Write, or Think.
        let columns = choose_columns(100);
        assert!(columns.show_cache_hit && !columns.show_cache_read && !columns.show_thinking);

        let header = Row::new(columns.headers().into_iter().map(Cell::from));
        let data_row = Row::new(columns.build_row(
            "model",
            "api",
            "client",
            1,
            100,
            20,
            300,
            40,
            5,
            465,
            0.1,
            0,
            CostScale::Item,
            Style::default(),
            false,
            0.0,
            None,
        ));
        let total_row =
            Row::new(columns.build_total_row(1, 100, 20, 300, 40, 5, 465, 0.1, 0, None));

        let area = Rect::new(0, 0, 100, 3);
        let mut buf = Buffer::empty(area);
        let table = Table::new([data_row, total_row], columns.widths()).header(header);
        Widget::render(table, area, &mut buf);

        let row_str = |y: u16| -> String {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        };
        let rendered_data = row_str(1);
        let rendered_total = row_str(2);

        // Input folds to 100 + 300 + 40 = 440, Output folds to 20 + 5 = 25,
        // Cache% uses raw input (300 / 440 = 68.2%), Total stays 465.
        for rendered in [&rendered_data, &rendered_total] {
            assert!(rendered.contains("440"), "{rendered}");
            assert!(rendered.contains("25"), "{rendered}");
            assert!(rendered.contains("68.2%"), "{rendered}");
            assert!(rendered.contains("465"), "{rendered}");
        }
    }

    #[test]
    fn unpriced_zero_cost_rows_render_em_dash_in_tui_table() {
        use ratatui::buffer::Buffer;
        use ratatui::widgets::Widget;

        let columns = choose_columns_with_config(100, &ColumnConfig::default());
        let header = Row::new(columns.headers().into_iter().map(Cell::from));
        let data_row = Row::new(columns.build_row(
            "custom-local",
            "",
            "Custom",
            2,
            100,
            50,
            0,
            0,
            0,
            150,
            0.0,
            2,
            CostScale::Item,
            Style::default(),
            false,
            0.0,
            None,
        ));
        let total_row = Row::new(columns.build_total_row(2, 100, 50, 0, 0, 0, 150, 0.0, 2, None));

        let area = Rect::new(0, 0, 100, 3);
        let mut buf = Buffer::empty(area);
        let table = Table::new([data_row, total_row], columns.widths()).header(header);
        Widget::render(table, area, &mut buf);

        let row_str = |y: u16| -> String {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        };
        for y in [1, 2] {
            let rendered = row_str(y);
            assert!(rendered.contains('—'), "row {y}: {rendered}");
            assert!(!rendered.contains("$0.00"), "row {y}: {rendered}");
        }
    }

    #[test]
    fn choose_columns_with_compare_preserves_width_invariants() {
        for width in 32..=140 {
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
            assert!(
                min_width <= width,
                "compare width {width}: required {min_width} exceeds available {width}"
            );
            if width >= 40 {
                assert!(cols.show_delta, "expected Δ% column at width {width}");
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
    fn rendered_headers_tabs_and_back_button_align_with_hit_tests() {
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

            assert!(top_row.contains("Models"));
            assert!(top_row.contains("History"));
            assert!(top_row.contains("Sessions"));
            assert!(top_row.contains("[Profile]"));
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

            assert!(
                header_row.contains("Total▼"),
                "missing sort arrow: {header_row}"
            );
            for (needle, expected) in [
                ("Model", SortColumn::Name),
                ("Total▼", SortColumn::Total),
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

        // Drilled state shows clickable [← Back] pill matching back_hit().
        app.drill_breadcrumb = Some("This Month › claude-sonnet-4".to_string());
        let area = Rect::new(0, 0, 100, 16);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 16)).unwrap();
        terminal
            .draw(|f| render_with_profile_tab(f, area, &app, Some(false)))
            .unwrap();
        let buf = terminal.backend().buffer();
        let top_row: String = (0..100).map(|x| buf[(x, 0)].symbol()).collect();
        let byte_idx = top_row.find("[← Back]").expect("[← Back]");
        let col = top_row[..byte_idx].chars().count() as u16 + 2;
        assert!(back_hit(area, &app, col, 0));
    }

    #[test]
    fn other_api_provider_label_renders_for_unmapped_models() {
        let mut mu = crate::types::ModelUsage {
            provider: "opencode".to_string(),
            model: "local-test-model".to_string(),
            raw_model: "local-test-model".to_string(),
            input_tokens: 100,
            output_tokens: 50,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            thinking_tokens: 0,
            cost_usd: 0.5,
            request_count: 1,
            unpriced_requests: 0,
        };
        let (_, api_col, _) = model_columns(crate::types::GroupBy::Model, &mu, "");
        assert_eq!(api_col, "Other");

        // GroupBy::Client aggregate rows have empty model/raw_model and keep empty API cell.
        mu.model.clear();
        mu.raw_model.clear();
        let (_, client_api_col, _) = model_columns(crate::types::GroupBy::Client, &mu, "");
        assert_eq!(client_api_col, "");
    }
}
