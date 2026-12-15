use std::collections::HashMap;
use std::fmt::Write;

use ratatui::layout::{Constraint, Flex, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::display::display_client;
use crate::render::{format_cost, format_tokens_short};
use crate::tui::app::App;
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

/// Interactive cursor state for the provider filter modal.
#[derive(Debug, Clone, Default)]
pub struct ProviderFilterState {
    pub selected: usize,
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

    let inner_height_est = usize::from(popup_height.saturating_sub(2));
    let visible_rows_est = inner_height_est.saturating_sub(2);
    let selected = app
        .provider_filter_state
        .selected
        .min(options.len().saturating_sub(1));
    let scroll_offset = if visible_rows_est > 0 && selected >= visible_rows_est {
        selected + 1 - visible_rows_est
    } else {
        0
    };

    let mut block = Block::default()
        .title(Span::styled(
            title,
            Style::default()
                .fg(theme::cyan())
                .bg(theme::surface())
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color).bg(theme::surface()))
        .style(theme::card());

    if visible_rows_est > 0 && total > visible_rows_est {
        let first = scroll_offset + 1;
        let last = (scroll_offset + visible_rows_est).min(total);
        block = block.title(
            Line::from(Span::styled(
                format!(" {first}–{last}/{total} "),
                Style::default().fg(theme::dim()).bg(theme::surface()),
            ))
            .right_aligned(),
        );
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
    let show_cost = !app.no_cost && inner_w >= 48;
    let show_reqs = inner_w >= 58;
    let metrics_width = usize::from(show_reqs) * 7 + 9 + usize::from(show_cost) * 11;
    let name_width = inner_w.saturating_sub(8 + metrics_width).max(8);

    // Column header
    let mut header_text = format!("      {:<name_width$}", "Provider");
    if show_reqs {
        let _ = write!(header_text, "{:>7}", "Reqs");
    }
    let _ = write!(header_text, "{:>9}", "Tokens");
    if show_cost {
        let _ = write!(header_text, "{:>11}", "Cost");
    }
    let header_line = Line::from(Span::styled(
        header_text,
        Style::default()
            .fg(theme::cyan())
            .bg(theme::surface())
            .add_modifier(Modifier::BOLD),
    ));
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
            let is_enabled = app.provider_enabled(&opt.id);
            let checkbox = if is_enabled { "[x]" } else { "[ ]" };
            let name = truncate_label(&opt.display_name, name_width);

            let mut metrics = String::new();
            if show_reqs {
                let _ = write!(metrics, "{:>7}", format_tokens_short(opt.requests));
            }
            let _ = write!(metrics, "{:>9}", format_tokens_short(opt.tokens));
            if show_cost {
                let _ = write!(metrics, "{:>11}", format_cost(opt.cost_usd));
            }

            let bg = if is_selected {
                theme::accent_dim()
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
            } else if is_enabled {
                theme::fg()
            } else {
                theme::dim()
            };
            let base = if is_selected {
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

            let used = 6 + name_width + metrics.len();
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

    // Footer keybinding hints
    let footer = Line::from(vec![
        Span::styled(" j/k", theme::status_key()),
        Span::styled(" move  ", theme::status_bar()),
        Span::styled("Space/Enter", theme::status_key()),
        Span::styled(" toggle  ", theme::status_bar()),
        Span::styled("a", theme::status_key()),
        Span::styled(" all/none  ", theme::status_bar()),
        Span::styled("p/Esc", theme::status_key()),
        Span::styled(" close", theme::status_bar()),
    ]);
    frame.render_widget(Paragraph::new(footer), chunks[2]);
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
        terminal
            .draw(|frame| dashboard::render(frame, &app))
            .expect("render scrolled provider modal");
        let scrolled = buffer_text(&terminal);
        assert!(scrolled.contains("3–20/20"), "{scrolled}");
    }
}
