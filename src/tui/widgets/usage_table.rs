use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Block, Borders, Cell, Row, Table, TableState};
use ratatui::Frame;

use crate::config::ColumnConfig;
use crate::display;
use crate::render::{format_cache_hit, format_cost, format_tokens_short};
use crate::tui::app::{App, HoverTarget};
use crate::tui::diff::RowKey;
use crate::tui::theme;

/// Render the main usage detail table.
#[allow(clippy::too_many_lines)]
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let title = if app.show_sessions {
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

    // Empty state
    let is_empty = if app.show_sessions {
        app.detail_sessions.is_empty()
    } else {
        app.detail_models.is_empty() && app.history_summaries.is_empty()
    };
    if is_empty {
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

    // Determine which columns fit, then mask with user config toggles
    let cols = choose_columns(inner.width as usize).mask(&app.config.columns);

    // Build header
    let header_cells: Vec<Cell> = cols
        .headers()
        .into_iter()
        .map(|h| Cell::from(Span::styled(h, theme::header())))
        .collect();
    let header = Row::new(header_cells).height(1);

    // Build data rows
    let mut rows: Vec<Row> = Vec::new();

    if app.show_sessions && !app.detail_sessions.is_empty() {
        for sess in &app.detail_sessions {
            let name_col = format!(
                "{} · {} ({})",
                sess.date.format("%m-%d"),
                sess.session_id,
                display::display_model(&sess.dominant_model)
            );
            let api_col = display::infer_api_provider(&sess.dominant_model).to_string();
            let client_col = display::display_client(&sess.client).into_owned();
            let cells = cols.build_row(
                &name_col,
                &api_col,
                &client_col,
                0,
                sess.input_tokens,
                sess.output_tokens,
                sess.cache_read_tokens,
                sess.cache_creation_tokens,
                sess.thinking_tokens,
                sess.total_tokens,
                sess.cost,
                0,
                crate::render::CostScale::Item,
                theme::text(),
                false,
                0.0,
            );
            rows.push(Row::new(cells).height(1));
        }
    } else if app.show_history && !app.history_summaries.is_empty() {
        // History mode: show per-period summaries with sub-rows
        let today = crate::timestamp::today_in(app.config.timezone);
        for summary in &app.history_summaries {
            let is_current = match app.scope {
                crate::tui::app::Scope::Today | crate::tui::app::Scope::Week => {
                    // Daily aggregation: it's current only if it is exactly today
                    summary.date == today
                }
                crate::tui::app::Scope::Month | crate::tui::app::Scope::AllTime => {
                    // Weekly aggregation: it's current if today falls within this week's 7-day span
                    let week_end = summary.date + chrono::Duration::days(6);
                    today >= summary.date && today <= week_end
                }
            };

            let header_style = theme::text_bold();
            let sub_style = theme::text();
            let period_scale = match app.scope {
                crate::tui::app::Scope::Today | crate::tui::app::Scope::Week => {
                    crate::render::CostScale::Daily {
                        budget: app.config.budget.daily,
                    }
                }
                crate::tui::app::Scope::Month | crate::tui::app::Scope::AllTime => {
                    crate::render::CostScale::Weekly {
                        budget: app.config.budget.weekly,
                    }
                }
            };

            // Period summary row
            let total = summary.total_input
                + summary.total_output
                + summary.total_cache()
                + summary.total_thinking;
            let period_cells = cols.build_row(
                &summary.label,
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
                if app.config.no_cost {
                    0
                } else {
                    summary.unpriced_requests
                },
                period_scale,
                header_style,
                is_current,
                0.0, // no per-cell highlight on period header
            );
            rows.push(Row::new(period_cells).height(1));

            // Model sub-rows under each period header
            {
                for mu in &summary.models {
                    let model_total = mu.total_tokens();

                    let intensity = if is_current {
                        let row_key = RowKey::from(mu);
                        app.highlight_intensity(&row_key)
                    } else {
                        0.0
                    };

                    // Columns depend on group-by mode (same as normal view)
                    let (name_col, api_col, client_col) = match app.group_by {
                        crate::types::GroupBy::Model => (
                            format!("  {}", display::display_model(&mu.model)),
                            display::infer_api_provider(mu.effective_raw_model()).to_string(),
                            String::new(),
                        ),
                        crate::types::GroupBy::ModelClient => (
                            format!("  {}", display::display_model(&mu.model)),
                            display::infer_api_provider(mu.effective_raw_model()).to_string(),
                            display::display_client(&mu.provider).into_owned(),
                        ),
                        crate::types::GroupBy::Client => (
                            format!("  {}", display::display_client(&mu.provider)),
                            String::new(),
                            String::new(),
                        ),
                    };

                    let hovered = matches!(
                        app.hovered.as_ref(),
                        Some(HoverTarget::TableRow(hovered_key)) if hovered_key == &RowKey::from(mu)
                    );
                    let sub_style = if hovered {
                        sub_style.bg(theme::SURFACE_HOVER)
                    } else {
                        sub_style
                    };
                    let sub_cells = cols.build_row(
                        &name_col,
                        &api_col,
                        &client_col,
                        mu.request_count,
                        mu.input_tokens,
                        mu.output_tokens,
                        mu.cache_read_tokens,
                        mu.cache_creation_tokens,
                        mu.thinking_tokens,
                        model_total,
                        mu.cost_usd,
                        if app.config.no_cost {
                            0
                        } else {
                            mu.unpriced_requests
                        },
                        crate::render::CostScale::Item,
                        sub_style,
                        is_current,
                        intensity,
                    );
                    rows.push(Row::new(sub_cells).height(1));
                }
            }
        }
    } else {
        // Normal mode: flat list for the scope
        for mu in &app.detail_models {
            let total = mu.total_tokens();

            // Columns depend on group-by mode.
            // Use raw_model for API provider inference (retains routing
            // prefix like "vertexai."), normalized model for display name.
            let (name_col, api_col, client_col) = match app.group_by {
                crate::types::GroupBy::Model => (
                    display::display_model(&mu.model),
                    display::infer_api_provider(mu.effective_raw_model()).to_string(),
                    String::new(),
                ),
                crate::types::GroupBy::ModelClient => (
                    display::display_model(&mu.model),
                    display::infer_api_provider(mu.effective_raw_model()).to_string(),
                    display::display_client(&mu.provider).into_owned(),
                ),
                crate::types::GroupBy::Client => (
                    display::display_client(&mu.provider).into_owned(),
                    String::new(),
                    String::new(),
                ),
            };

            // Look up per-row highlight intensity
            let row_key = RowKey::from(mu);
            let intensity = app.highlight_intensity(&row_key);

            let hovered = matches!(
                app.hovered.as_ref(),
                Some(HoverTarget::TableRow(hovered_key)) if hovered_key == &row_key
            );
            let row_style = if hovered {
                theme::text().bg(theme::SURFACE_HOVER)
            } else {
                theme::text()
            };
            let cells = cols.build_row(
                &name_col,
                &api_col,
                &client_col,
                mu.request_count,
                mu.input_tokens,
                mu.output_tokens,
                mu.cache_read_tokens,
                mu.cache_creation_tokens,
                mu.thinking_tokens,
                total,
                mu.cost_usd,
                if app.config.no_cost {
                    0
                } else {
                    mu.unpriced_requests
                },
                app.cost_scale_for(app.scope),
                row_style,
                true,
                intensity,
            );
            rows.push(Row::new(cells).height(1));
        }
    }

    // Total row
    let total_cells = cols.build_total_row(
        app.detail_total_requests,
        app.detail_total_input,
        app.detail_total_output,
        app.detail_total_cache_read,
        app.detail_total_cache_write,
        app.detail_total_thinking,
        app.detail_total_tokens,
        app.detail_total_cost,
        app.detail_total_unpriced,
    );
    rows.push(Row::new(total_cells).height(1));

    let row_count = rows.len();
    let table = Table::new(rows, cols.widths())
        .header(header)
        .row_highlight_style(theme::text().add_modifier(Modifier::REVERSED));

    // Apply scroll offset via TableState
    let offset = app.scroll_offset as usize;
    let mut table_state =
        TableState::default().with_offset(offset.min(row_count.saturating_sub(1)));
    frame.render_stateful_widget(table, inner, &mut table_state);

    // Clamp scroll_offset if it exceeds available rows (borrow after rendering)
    // This is a visual-only clamp; actual state clamping happens in app.rs
}

/// Return the model row under a terminal coordinate, accounting for the
/// table header and current scroll offset. Non-model rows are not interactive.
#[must_use]
pub(crate) fn row_at(area: Rect, app: &App, column: u16, row: u16) -> Option<RowKey> {
    let inner = Block::default().borders(Borders::ALL).inner(area);
    if inner.height < 3
        || inner.width < 20
        || app.show_sessions
        || (app.detail_models.is_empty() && app.history_summaries.is_empty())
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

// ── Column management ─────────────────────────────────────────────────────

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
}

impl ColumnSet {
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

    fn widths(self) -> Vec<Constraint> {
        let mut w: Vec<Constraint> = vec![Constraint::Min(12)]; // Model
        if self.show_api {
            w.push(Constraint::Length(12));
        }
        if self.show_client {
            w.push(Constraint::Length(14));
        }
        if self.show_requests {
            w.push(Constraint::Length(6));
        }
        if self.show_input {
            w.push(Constraint::Length(8));
        }
        if self.show_output {
            w.push(Constraint::Length(8));
        }
        if self.show_cache_read {
            w.push(Constraint::Length(8));
        }
        if self.show_cache_write {
            w.push(Constraint::Length(8));
        }
        if self.show_cache_hit {
            w.push(Constraint::Length(7));
        }
        if self.show_thinking {
            w.push(Constraint::Length(8));
        }
        if self.show_total {
            w.push(Constraint::Length(8));
        }
        if self.show_cost {
            w.push(Constraint::Length(10));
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
        unpriced_requests: u64,
        cost_scale: crate::render::CostScale,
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
            cells.push(build_cost_cell(
                cost,
                unpriced_requests,
                cost_scale,
                base_style,
                use_color,
                highlight_intensity,
            ));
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
        cells
    }
}

fn build_cost_cell(
    cost: f64,
    unpriced_requests: u64,
    cost_scale: crate::render::CostScale,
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

/// Choose which columns to display based on terminal width.
fn choose_columns(width: usize) -> ColumnSet {
    if width >= 120 {
        // All columns including cache, cache hit %, and thinking
        ColumnSet {
            show_api: true,
            show_client: true,
            show_requests: true,
            show_input: true,
            show_output: true,
            show_cache_read: true,
            show_cache_write: true,
            show_cache_hit: true,
            show_thinking: true,
            show_total: true,
            show_cost: true,
        }
    } else if width >= 94 {
        ColumnSet {
            show_api: true,
            show_client: true,
            show_requests: true,
            show_input: true,
            show_output: true,
            show_cache_read: false,
            show_cache_write: false,
            show_cache_hit: true,
            show_thinking: false,
            show_total: true,
            show_cost: true,
        }
    } else if width >= 86 {
        ColumnSet {
            show_api: true,
            show_client: true,
            show_requests: true,
            show_input: true,
            show_output: true,
            show_cache_read: false,
            show_cache_write: false,
            show_cache_hit: false,
            show_thinking: false,
            show_total: true,
            show_cost: true,
        }
    } else if width >= 70 {
        ColumnSet {
            show_api: true,
            show_client: false,
            show_requests: true,
            show_input: true,
            show_output: true,
            show_cache_read: false,
            show_cache_write: false,
            show_cache_hit: false,
            show_thinking: false,
            show_total: true,
            show_cost: true,
        }
    } else if width >= 57 {
        ColumnSet {
            show_api: false,
            show_client: false,
            show_requests: true,
            show_input: true,
            show_output: true,
            show_cache_read: false,
            show_cache_write: false,
            show_cache_hit: false,
            show_thinking: false,
            show_total: true,
            show_cost: true,
        }
    } else if width >= 42 {
        ColumnSet {
            show_api: false,
            show_client: false,
            show_requests: true,
            show_input: false,
            show_output: false,
            show_cache_read: false,
            show_cache_write: false,
            show_cache_hit: false,
            show_thinking: false,
            show_total: true,
            show_cost: true,
        }
    } else {
        ColumnSet {
            show_api: false,
            show_client: false,
            show_requests: false,
            show_input: false,
            show_output: false,
            show_cache_read: false,
            show_cache_write: false,
            show_cache_hit: false,
            show_thinking: false,
            show_total: true,
            show_cost: true,
        }
    }
}

/// Apply the green highlight effect to a cell style based on intensity.
/// Returns the original style if intensity is 0.
fn apply_highlight(normal: Style, intensity: f64) -> Style {
    if intensity <= 0.0 {
        return normal;
    }
    // Extract the foreground colour from the normal style, defaulting to FG
    let normal_fg = normal.fg.unwrap_or(theme::FG);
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
            0,
            crate::render::CostScale::Item,
            Style::default(),
            false,
            0.0,
        );
        let total = columns.build_total_row(1, 2, 3, 0, 0, 0, 5, 0.1, 0);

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
            0,
            crate::render::CostScale::Item,
            Style::default(),
            false,
            0.0,
        ));
        let total_row = Row::new(columns.build_total_row(1, 100, 20, 300, 40, 5, 465, 0.1, 0));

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

        let columns = choose_columns(100).mask(&ColumnConfig::default());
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
            crate::render::CostScale::Item,
            Style::default(),
            false,
            0.0,
        ));
        let total_row = Row::new(columns.build_total_row(2, 100, 50, 0, 0, 0, 150, 0.0, 2));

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
}
