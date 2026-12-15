use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Block, Borders, Cell, Row, Table, TableState};
use ratatui::Frame;

use crate::config::ColumnConfig;
use crate::display;
use crate::render::{format_cache_hit, format_cost, format_tokens_short, CostScale};
use crate::tui::app::{App, HoverTarget};
use crate::tui::diff::RowKey;
use crate::tui::theme;

/// Render the main usage detail table.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let title = if let Some(ref breadcrumb) = app.drill_breadcrumb {
        format!(" {breadcrumb} ")
    } else if app.show_sessions {
        format!(" {} · Sessions ", app.scope.label())
    } else if app.show_history {
        format!(" {} · History ", app.scope.label())
    } else {
        format!(" {} ", app.scope.label())
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border())
        .title(Span::styled(title, theme::header()))
        .style(theme::text());

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 3 || inner.width < 20 {
        return;
    }

    if is_table_empty(app) {
        let msg = if app.applied_filter.is_empty() {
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
        .alignment(ratatui::layout::Alignment::Center);
        let centered_area = Rect::new(inner.x, inner.y + inner.height / 2, inner.width, 1);
        frame.render_widget(paragraph, centered_area);
        return;
    }

    let mut row_specs = build_row_specs(app);
    row_specs.push(TableRowSpec {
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
        cost_scale: CostScale::Item,
        base_style: theme::total_row(),
        use_color: false,
        highlight_intensity: 0.0,
        is_total: true,
    });

    let row_count = row_specs.len();
    let data_row_count = row_count.saturating_sub(1);
    let offset = (app.scroll_offset as usize).min(row_count.saturating_sub(1));
    let body_height = inner.height.saturating_sub(1) as usize;
    let visible_end = offset.saturating_add(body_height).min(row_count);

    // Inspect actual max formatted cell widths across currently visible rows.
    let natural_widths = ColumnWidths::from_rows(&row_specs[offset..visible_end]);
    let cols = choose_columns_for(inner.width as usize, natural_widths).mask(&app.config.columns);

    let header_cells: Vec<Cell> = cols
        .headers()
        .into_iter()
        .map(|h| Cell::from(Span::styled(h, theme::header())))
        .collect();
    let header = Row::new(header_cells).height(1);

    let rows: Vec<Row> = row_specs
        .iter()
        .map(|spec| Row::new(spec.to_cells(cols)).height(1))
        .collect();

    let table = Table::new(rows, cols.widths())
        .header(header)
        .row_highlight_style(theme::text().add_modifier(Modifier::REVERSED));

    let mut table_state = TableState::default()
        .with_offset(offset)
        .with_selected(app.selected_row.filter(|&idx| idx < data_row_count));
    frame.render_stateful_widget(table, inner, &mut table_state);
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

/// Return `true` when `(column, row)` lies on the rendered table header row.
#[must_use]
pub(crate) fn is_header_at(area: Rect, app: &App, column: u16, row: u16) -> bool {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    inner.height >= 3
        && inner.width >= 20
        && !is_table_empty(app)
        && column >= inner.x
        && column < inner.x.saturating_add(inner.width)
        && row == inner.y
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

/// Return the model row under a terminal coordinate, accounting for the
/// table header and current scroll offset. Non-model rows are not interactive.
#[must_use]
pub(crate) fn row_at(area: Rect, app: &App, column: u16, row: u16) -> Option<RowKey> {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if inner.height < 3
        || inner.width < 20
        || app.show_sessions
        || is_table_empty(app)
        || column < inner.x
        || column >= inner.x.saturating_add(inner.width)
        || row < inner.y.saturating_add(1)
        || row >= inner.y.saturating_add(inner.height)
    {
        return None;
    }

    let body_index = body_row_index(inner, app.scroll_offset, row)?;
    row_keys(app).get(body_index).and_then(Clone::clone)
}

fn body_row_index(inner: Rect, scroll_offset: u16, row: u16) -> Option<usize> {
    (row >= inner.y.saturating_add(1) && row < inner.y.saturating_add(inner.height)).then(|| {
        scroll_offset.saturating_add(row.saturating_sub(inner.y).saturating_sub(1)) as usize
    })
}

fn row_keys(app: &App) -> Vec<Option<RowKey>> {
    let mut rows: Vec<Option<RowKey>> = if app.show_sessions && !app.detail_sessions.is_empty() {
        vec![None; app.detail_sessions.len()]
    } else if app.show_history && !app.history_summaries.is_empty() {
        app.history_summaries
            .iter()
            .flat_map(|summary| {
                std::iter::once(None)
                    .chain(summary.models.iter().map(|model| Some(RowKey::from(model))))
            })
            .collect()
    } else {
        app.detail_models
            .iter()
            .map(|model| Some(RowKey::from(model)))
            .collect()
    };
    rows.push(None); // TOTAL row
    rows
}

fn build_row_specs(app: &App) -> Vec<TableRowSpec> {
    if app.show_sessions && !app.detail_sessions.is_empty() {
        build_session_row_specs(app)
    } else if app.show_history && !app.history_summaries.is_empty() {
        build_history_row_specs(app)
    } else {
        build_model_row_specs(app)
    }
}

fn build_session_row_specs(app: &App) -> Vec<TableRowSpec> {
    app.detail_sessions
        .iter()
        .map(|sess| TableRowSpec {
            col0: format!(
                "{} · {} ({})",
                sess.date.format("%m-%d"),
                sess.session_id,
                display::display_model(&sess.dominant_model)
            ),
            col1: display::infer_api_provider(&sess.dominant_model).to_string(),
            col2: display::display_client(&sess.client).into_owned(),
            requests: 0,
            input: sess.input_tokens,
            output: sess.output_tokens,
            cache_read: sess.cache_read_tokens,
            cache_write: sess.cache_creation_tokens,
            thinking: sess.thinking_tokens,
            total: sess.total_tokens,
            cost: sess.cost,
            cost_scale: CostScale::Item,
            base_style: theme::text(),
            use_color: false,
            highlight_intensity: 0.0,
            is_total: false,
        })
        .collect()
}

fn build_history_row_specs(app: &App) -> Vec<TableRowSpec> {
    let mut specs = Vec::new();
    let today = crate::timestamp::today_in(app.config.timezone);
    for summary in &app.history_summaries {
        let is_current = match app.scope {
            crate::tui::app::Scope::Today | crate::tui::app::Scope::Week => summary.date == today,
            crate::tui::app::Scope::Month | crate::tui::app::Scope::AllTime => {
                let week_end = summary.date + chrono::Duration::days(6);
                today >= summary.date && today <= week_end
            }
        };

        let period_scale = match app.scope {
            crate::tui::app::Scope::Today | crate::tui::app::Scope::Week => CostScale::Daily {
                budget: app.config.budget.daily,
            },
            crate::tui::app::Scope::Month | crate::tui::app::Scope::AllTime => CostScale::Weekly {
                budget: app.config.budget.weekly,
            },
        };

        let total = summary.total_input
            + summary.total_output
            + summary.total_cache()
            + summary.total_thinking;
        specs.push(TableRowSpec {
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
            cost_scale: period_scale,
            base_style: theme::text_bold(),
            use_color: is_current,
            highlight_intensity: 0.0,
            is_total: false,
        });

        for mu in &summary.models {
            let model_total = mu.total_tokens();
            let intensity = if is_current {
                app.highlight_intensity(&RowKey::from(mu))
            } else {
                0.0
            };
            let (name_col, api_col, client_col) = model_columns(app.group_by, mu, "  ");
            let hovered = matches!(
                app.hovered.as_ref(),
                Some(HoverTarget::TableRow(hovered_key)) if hovered_key == &RowKey::from(mu)
            );
            let sub_style = if hovered {
                theme::text().bg(theme::surface_hover())
            } else {
                theme::text()
            };
            specs.push(TableRowSpec {
                col0: name_col,
                col1: api_col,
                col2: client_col,
                requests: mu.request_count,
                input: mu.input_tokens,
                output: mu.output_tokens,
                cache_read: mu.cache_read_tokens,
                cache_write: mu.cache_creation_tokens,
                thinking: mu.thinking_tokens,
                total: model_total,
                cost: mu.cost_usd,
                cost_scale: CostScale::Item,
                base_style: sub_style,
                use_color: is_current,
                highlight_intensity: intensity,
                is_total: false,
            });
        }
    }
    specs
}

fn build_model_row_specs(app: &App) -> Vec<TableRowSpec> {
    app.detail_models
        .iter()
        .map(|mu| {
            let total = mu.total_tokens();
            let (name_col, api_col, client_col) = model_columns(app.group_by, mu, "");
            let row_key = RowKey::from(mu);
            let intensity = app.highlight_intensity(&row_key);
            let hovered = matches!(
                app.hovered.as_ref(),
                Some(HoverTarget::TableRow(hovered_key)) if hovered_key == &row_key
            );
            let row_style = if hovered {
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
                total,
                cost: mu.cost_usd,
                cost_scale: app.cost_scale_for(app.scope),
                base_style: row_style,
                use_color: true,
                highlight_intensity: intensity,
                is_total: false,
            }
        })
        .collect()
}

fn model_columns(
    group_by: crate::types::GroupBy,
    mu: &crate::types::ModelUsage,
    prefix: &str,
) -> (String, String, String) {
    match group_by {
        crate::types::GroupBy::Model => (
            format!("{prefix}{}", display::display_model(&mu.model)),
            display::infer_api_provider(mu.effective_raw_model()).to_string(),
            String::new(),
        ),
        crate::types::GroupBy::ModelClient => (
            format!("{prefix}{}", display::display_model(&mu.model)),
            display::infer_api_provider(mu.effective_raw_model()).to_string(),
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
    cost_scale: CostScale,
    base_style: Style,
    use_color: bool,
    highlight_intensity: f64,
    is_total: bool,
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
                self.cost_scale,
                self.base_style,
                self.use_color,
                self.highlight_intensity,
            )
        }
    }
}

/// Natural column widths derived from headers and formatted cell contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ColumnWidths {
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

    #[must_use]
    fn from_rows(rows: &[TableRowSpec]) -> Self {
        let mut w = Self {
            model_min: 12,
            api: "API".len(),
            client: "Client".len(),
            requests: "Reqs".len(),
            input_raw: "Input".len(),
            input_no_read: "Input".len(),
            input_no_write: "Input".len(),
            input_folded: "Input".len(),
            output_raw: "Output".len(),
            output_folded: "Output".len(),
            cache_read: "C.Read".len(),
            cache_write: "C.Write".len(),
            cache_hit: "Cache%".len(),
            thinking: "Think".len(),
            total: "Total".len(),
            cost: "Cost".len(),
        };

        for row in rows {
            w.api = w.api.max(row.col1.chars().count());
            w.client = w.client.max(row.col2.chars().count());
            if row.is_total || row.requests > 0 {
                w.requests = w.requests.max(format_tokens_short(row.requests).len());
            }
            w.input_raw = w.input_raw.max(format_tokens_short(row.input).len());
            w.input_no_read = w
                .input_no_read
                .max(format_tokens_short(row.input.saturating_add(row.cache_read)).len());
            w.input_no_write = w
                .input_no_write
                .max(format_tokens_short(row.input.saturating_add(row.cache_write)).len());
            w.input_folded = w.input_folded.max(
                format_tokens_short(
                    row.input
                        .saturating_add(row.cache_read)
                        .saturating_add(row.cache_write),
                )
                .len(),
            );
            w.output_raw = w.output_raw.max(format_tokens_short(row.output).len());
            w.output_folded = w
                .output_folded
                .max(format_tokens_short(row.output.saturating_add(row.thinking)).len());
            w.cache_read = w.cache_read.max(format_tokens_short(row.cache_read).len());
            w.cache_write = w
                .cache_write
                .max(format_tokens_short(row.cache_write).len());
            w.cache_hit = w
                .cache_hit
                .max(format_cache_hit(row.input, row.cache_read, row.cache_write).len());
            w.thinking = w.thinking.max(format_tokens_short(row.thinking).len());
            w.total = w.total.max(format_tokens_short(row.total).len());
            w.cost = w.cost.max(format_cost(row.cost).len());
        }

        w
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
    fn base(mut widths: ColumnWidths, available_width: usize) -> Self {
        let base_other = widths.total.saturating_add(widths.cost).saturating_add(2);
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
            show_total: true,
            show_cost: true,
            widths,
        }
    }

    #[must_use]
    const fn with_step(mut self, step: AdmissionStep) -> Self {
        match step {
            AdmissionStep::Requests => self.show_requests = true,
            AdmissionStep::InputOutput => {
                self.show_input = true;
                self.show_output = true;
            }
            AdmissionStep::Api => self.show_api = true,
            AdmissionStep::Client => self.show_client = true,
            AdmissionStep::CacheHit => self.show_cache_hit = true,
            AdmissionStep::CacheReadWrite => {
                self.show_cache_read = true;
                self.show_cache_write = true;
            }
            AdmissionStep::Thinking => self.show_thinking = true,
        }
        self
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

    /// Mask responsive column choices against user config toggles.
    /// A column is only shown if both the responsive set AND config allow it.
    fn mask(self, cfg: &ColumnConfig) -> Self {
        Self {
            show_api: self.show_api && cfg.api_provider,
            show_client: self.show_client && cfg.client,
            show_requests: self.show_requests && cfg.requests,
            show_input: self.show_input && cfg.input,
            show_output: self.show_output && cfg.output,
            show_cache_read: self.show_cache_read && cfg.cache_read,
            show_cache_write: self.show_cache_write && cfg.cache_write,
            show_cache_hit: self.show_cache_hit && cfg.cache_hit,
            show_thinking: self.show_thinking && cfg.thinking,
            show_total: self.show_total && cfg.total_tokens,
            show_cost: self.show_cost && cfg.cost,
            widths: self.widths,
        }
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

    fn headers(self) -> Vec<String> {
        let mut h = vec!["Model".to_string()];
        if self.show_api {
            h.push("API".to_string());
        }
        if self.show_client {
            h.push("Client".to_string());
        }
        if self.show_requests {
            h.push("Reqs".to_string());
        }
        if self.show_input {
            h.push("Input".to_string());
        }
        if self.show_output {
            h.push("Output".to_string());
        }
        if self.show_cache_read {
            h.push("C.Read".to_string());
        }
        if self.show_cache_write {
            h.push("C.Write".to_string());
        }
        if self.show_cache_hit {
            h.push("Cache%".to_string());
        }
        if self.show_thinking {
            h.push("Think".to_string());
        }
        if self.show_total {
            h.push("Total".to_string());
        }
        if self.show_cost {
            h.push("Cost".to_string());
        }
        h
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
        w
    }

    #[allow(clippy::too_many_arguments)]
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
        cost_scale: CostScale,
        base_style: Style,
        use_color: bool,
        highlight_intensity: f64,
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
            let cost_s = format_cost(cost);
            let normal_cost = if use_color {
                base_style.fg(theme::cost_color_for(cost, cost_scale))
            } else {
                base_style
            };
            let cost_style = apply_highlight(normal_cost, highlight_intensity);
            cells.push(Cell::from(Span::styled(cost_s, cost_style)));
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
            cells.push(Cell::from(Span::styled(format_cost(total_cost), style)));
        }
        cells
    }
}

/// Choose which columns to display using dynamic natural column widths and atomic pair admission.
#[must_use]
fn choose_columns_for(width: usize, natural_widths: ColumnWidths) -> ColumnSet {
    let mut cols = ColumnSet::base(natural_widths, width);
    for step in [
        AdmissionStep::Requests,
        AdmissionStep::InputOutput,
        AdmissionStep::Api,
        AdmissionStep::Client,
        AdmissionStep::CacheHit,
        AdmissionStep::CacheReadWrite,
        AdmissionStep::Thinking,
    ] {
        let candidate = cols.with_step(step);
        if candidate.min_total_width() <= width {
            cols = candidate;
        } else {
            break;
        }
    }
    cols
}

/// Choose which columns to display based on terminal width using legacy defaults.
#[cfg(test)]
#[must_use]
fn choose_columns(width: usize) -> ColumnSet {
    choose_columns_for(width, ColumnWidths::legacy_default())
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

        let columns = choose_columns(100).mask(&config);

        assert_eq!(
            columns.headers(),
            ["Model", "API", "Client", "Input", "Output", "Cache%"]
        );
        assert_eq!(columns.headers().len(), columns.widths().len());
    }

    #[test]
    fn narrow_layout_still_applies_visibility_choices() {
        let mut config = ColumnConfig::default();
        config.cost = false;

        let columns = choose_columns(30).mask(&config);

        assert_eq!(columns.headers(), ["Model", "Total"]);
        assert_eq!(columns.headers().len(), columns.widths().len());
    }

    #[test]
    fn row_and_total_cells_match_visible_headers() {
        let mut config = ColumnConfig::default();
        config.total_tokens = false;
        let columns = choose_columns(100).mask(&config);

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
            CostScale::Item,
            Style::default(),
            false,
            0.0,
        );
        let total = columns.build_total_row(1, 2, 3, 0, 0, 0, 5, 0.1);

        assert_eq!(row.len(), columns.headers().len());
        assert_eq!(total.len(), columns.headers().len());
    }

    #[test]
    fn wide_layout_shows_cache_and_thinking_columns() {
        let config = ColumnConfig::default();
        let columns = choose_columns(120).mask(&config);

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
        let columns = choose_columns(90).mask(&config);

        assert_eq!(
            columns.headers(),
            ["Model", "API", "Client", "Reqs", "Input", "Output", "Total", "Cost"]
        );
    }

    #[test]
    fn hidden_cache_and_thinking_fold_into_input_and_output() {
        let config = ColumnConfig::default();

        // Narrow: no cache or thinking columns, so everything folds.
        let narrow = choose_columns(90).mask(&config);
        assert_eq!(narrow.folded_in_out(100, 20, 300, 40, 5), (440, 25));

        // Wide: cache and thinking have their own columns, so nothing folds.
        let wide = choose_columns(120).mask(&config);
        assert_eq!(wide.folded_in_out(100, 20, 300, 40, 5), (100, 20));

        // Only the hidden class folds: cache writes hidden, reads still shown.
        let partial = ColumnConfig {
            cache_write: false,
            ..ColumnConfig::default()
        };
        let partial = choose_columns(120).mask(&partial);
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
                let columns = choose_columns(width).mask(&config);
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
            cost_scale: CostScale::Item,
            base_style: Style::default(),
            use_color: false,
            highlight_intensity: 0.0,
            is_total: false,
        };
        let huge_cost_row = TableRowSpec {
            total: 125_000_000_000_000, // "125000.0B" (9 chars)
            cost: 1_234_567_890.0,      // "$1234567890" (11 chars)
            ..wide_row.clone()
        };

        let natural = ColumnWidths::from_rows(&[wide_row.clone(), huge_cost_row]);
        assert_eq!(natural.total, 9);
        assert_eq!(natural.cost, 11);

        // Verify pairs are always admitted/dropped atomically and fit within 32..=140.
        for width in 32..=140 {
            let cols = choose_columns_for(width, natural);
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
            let cols = choose_columns_for(usize::from(width), natural);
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
        let cols = choose_columns_for(120, wide_widths);
        let cost_constraint = cols.widths().pop().expect("cost constraint");
        assert_eq!(cost_constraint, Constraint::Length(10));
        assert!(cols.min_total_width() <= 120);
    }

    #[test]
    fn cache_hit_percentage_uses_raw_input_not_folded_input() {
        use ratatui::buffer::Buffer;
        use ratatui::widgets::Widget;

        // Width 100 shows Input, Output and Cache% but not C.Read, C.Write, or Think.
        let columns = choose_columns(100).mask(&ColumnConfig::default());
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
            CostScale::Item,
            Style::default(),
            false,
            0.0,
        ));
        let total_row = Row::new(columns.build_total_row(1, 100, 20, 300, 40, 5, 465, 0.1));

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
}
