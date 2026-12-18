use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Sparkline};
use ratatui::Frame;

use crate::render::{format_cost, format_tokens_short};
use crate::tui::app::{App, CardData, HoverTarget, Scope, SummaryCardVisibility};
use crate::tui::theme;

#[derive(Clone, Copy)]
#[allow(clippy::struct_excessive_bools)]
struct CardRenderOpts {
    active: bool,
    hovered: bool,
    show_sparklines: bool,
    show_compare: bool,
    no_cost: bool,
}

/// Render the visible summary cards: Today, This Week, This Month, All Time.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let show_sparklines = app.config.show_sparklines;
    let show_compare = app.show_compare;
    let no_cost = app.no_cost;
    let has_custom_range = app.custom_range.is_some();
    for (scope, card_area) in visible_card_areas(area, app.card_visibility) {
        let opts = CardRenderOpts {
            active: scope == app.scope && !has_custom_range,
            hovered: matches!(
                app.hovered.as_ref(),
                Some(HoverTarget::Card(hovered)) if *hovered == scope
            ),
            show_sparklines,
            show_compare,
            no_cost,
        };
        render_card(
            frame,
            card_area,
            &app.cards[scope.card_index()],
            app.cost_scale_for(scope),
            opts,
        );
    }
}

fn visible_card_areas(area: Rect, visibility: SummaryCardVisibility) -> Vec<(Scope, Rect)> {
    let visible_scopes: Vec<Scope> = Scope::ALL
        .into_iter()
        .filter(|scope| visibility.is_visible(*scope))
        .collect();
    let count = visibility.visible_count();
    if count == 0 {
        return Vec::new();
    }
    let constraints = vec![Constraint::Ratio(1, count as u32); count];
    let areas = Layout::horizontal(constraints).split(area);
    visible_scopes
        .into_iter()
        .zip(areas.iter().copied())
        .collect()
}

/// Return the visible scope card at a terminal coordinate, if any.
#[must_use]
pub(crate) fn scope_at(
    area: Rect,
    visibility: SummaryCardVisibility,
    column: u16,
    row: u16,
) -> Option<Scope> {
    visible_card_areas(area, visibility)
        .into_iter()
        .find_map(|(scope, card_area)| contains(card_area, column, row).then_some(scope))
}

fn contains(area: Rect, column: u16, row: u16) -> bool {
    column >= area.x
        && column < area.x.saturating_add(area.width)
        && row >= area.y
        && row < area.y.saturating_add(area.height)
}

#[allow(clippy::too_many_lines)]
fn render_card(
    frame: &mut Frame,
    area: Rect,
    card: &CardData,
    cost_scale: crate::render::CostScale,
    opts: CardRenderOpts,
) {
    let CardRenderOpts {
        active,
        hovered,
        show_sparklines,
        show_compare,
        no_cost,
    } = opts;
    let surface = if hovered {
        theme::surface_hover()
    } else {
        theme::surface()
    };
    let border_style = if active {
        theme::border().fg(theme::accent())
    } else if hovered {
        theme::border().fg(theme::accent_dim())
    } else {
        theme::border()
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(border_style)
        .style(theme::card().bg(surface));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 2 || inner.width < 8 {
        return;
    }

    let constraints = if no_cost {
        if show_compare {
            if inner.height >= 4 {
                vec![
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Min(1),
                ]
            } else if inner.height >= 3 {
                vec![
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Length(1),
                ]
            } else {
                vec![Constraint::Length(1), Constraint::Length(1)]
            }
        } else if inner.height >= 3 {
            vec![
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ]
        } else {
            vec![Constraint::Length(1), Constraint::Length(1)]
        }
    } else if show_compare {
        if inner.height >= 5 {
            vec![
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ]
        } else if inner.height >= 4 {
            vec![
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ]
        } else if inner.height >= 3 {
            vec![
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ]
        } else {
            vec![Constraint::Length(1), Constraint::Length(1)]
        }
    } else if inner.height >= 4 {
        vec![
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ]
    } else if inner.height >= 3 {
        vec![
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ]
    } else {
        vec![Constraint::Length(1), Constraint::Length(1)]
    };
    let card_areas = Layout::vertical(constraints).split(inner);

    let label_style = if active {
        theme::card_label()
            .bg(surface)
            .add_modifier(Modifier::UNDERLINED)
    } else {
        theme::card_label().bg(surface)
    };
    let trend_color = match card.trend.cmp(&0) {
        std::cmp::Ordering::Greater => theme::yellow(),
        std::cmp::Ordering::Less => theme::green(),
        std::cmp::Ordering::Equal => theme::dim(),
    };
    let label = Line::from(vec![
        Span::styled(card.label, label_style),
        Span::styled(
            format!(" {}", card.trend_symbol()),
            Style::default().fg(trend_color).bg(surface),
        ),
    ]);
    frame.render_widget(label, card_areas[0]);

    if no_cost {
        // Under `--no-cost`, display current tokens on row 1 (never `$0.00`)
        // and token delta on row 2 when Compare mode is active.
        let primary_tokens = Line::from(Span::styled(
            card.tokens_str(),
            theme::card_value().bg(surface),
        ));
        frame.render_widget(primary_tokens, card_areas[1]);

        if show_compare {
            if card_areas.len() >= 3 {
                let (delta_text, delta_color) =
                    format_card_delta(card, true, usize::from(card_areas[2].width));
                let delta_line = Line::from(Span::styled(
                    delta_text,
                    Style::default()
                        .fg(delta_color)
                        .bg(surface)
                        .add_modifier(Modifier::BOLD),
                ));
                frame.render_widget(delta_line, card_areas[2]);
            }
            if card_areas.len() >= 4 && !card.sparkline.is_empty() && show_sparklines {
                render_sparkline(frame, card_areas[3], &card.sparkline, active, surface);
            }
        } else if card_areas.len() >= 3 && !card.sparkline.is_empty() && show_sparklines {
            render_sparkline(frame, card_areas[2], &card.sparkline, active, surface);
        }
        return;
    }

    let cost_line = Line::from(Span::styled(
        card.cost_str(),
        theme::card_value()
            .fg(theme::cost_color_for(card.cost, cost_scale))
            .bg(surface),
    ));
    frame.render_widget(cost_line, card_areas[1]);

    if show_compare {
        if card_areas.len() >= 4 {
            let tokens_line = Line::from(Span::styled(
                card.tokens_str(),
                theme::card_secondary().bg(surface),
            ));
            frame.render_widget(tokens_line, card_areas[2]);

            let (delta_text, delta_color) =
                format_card_delta(card, false, usize::from(card_areas[3].width));
            let delta_line = Line::from(Span::styled(
                delta_text,
                Style::default()
                    .fg(delta_color)
                    .bg(surface)
                    .add_modifier(Modifier::BOLD),
            ));
            frame.render_widget(delta_line, card_areas[3]);

            if card_areas.len() >= 5 && !card.sparkline.is_empty() && show_sparklines {
                render_sparkline(frame, card_areas[4], &card.sparkline, active, surface);
            }
        } else if card_areas.len() >= 3 {
            let (delta_text, delta_color) =
                format_card_delta(card, false, usize::from(card_areas[2].width));
            let delta_line = Line::from(Span::styled(
                delta_text,
                Style::default()
                    .fg(delta_color)
                    .bg(surface)
                    .add_modifier(Modifier::BOLD),
            ));
            frame.render_widget(delta_line, card_areas[2]);
        }
    } else {
        if card_areas.len() >= 3 {
            let tokens_line = Line::from(Span::styled(
                card.tokens_str(),
                theme::card_secondary().bg(surface),
            ));
            frame.render_widget(tokens_line, card_areas[2]);
        }

        if card_areas.len() >= 4 && !card.sparkline.is_empty() && show_sparklines {
            render_sparkline(frame, card_areas[3], &card.sparkline, active, surface);
        }
    }
}

fn render_sparkline(
    frame: &mut Frame,
    area: Rect,
    sparkline_data: &[u64],
    active: bool,
    surface: Color,
) {
    let width = usize::from(area.width);
    let data = if sparkline_data.len() > width {
        &sparkline_data[sparkline_data.len() - width..]
    } else {
        sparkline_data
    };
    let sparkline = Sparkline::default().data(data).style(
        Style::default()
            .fg(if active {
                theme::accent()
            } else {
                theme::accent_dim()
            })
            .bg(surface),
    );
    frame.render_widget(sparkline, area);
}

/// Format a crisp period-over-period delta badge and semantic colour for a summary card.
#[must_use]
pub(crate) fn format_card_delta(
    card: &CardData,
    no_cost: bool,
    max_width: usize,
) -> (String, Color) {
    let Some(cmp) = card.comparison else {
        return ("—".to_string(), theme::dim());
    };

    if no_cost {
        if card.tokens == 0 && cmp.prev_tokens == 0 {
            return ("—".to_string(), theme::dim());
        }
        let Some(pct) = cmp.tokens_delta_pct else {
            let full = format!("new (+{})", format_tokens_short(card.tokens));
            let text = if full.len() <= max_width {
                full
            } else {
                "new".to_string()
            };
            return (text, theme::yellow());
        };
        let (pct_str, color) = theme::format_pct_delta(pct);
        let diff_sign = if card.tokens >= cmp.prev_tokens {
            "+"
        } else {
            "-"
        };
        let abs_diff = card.tokens.abs_diff(cmp.prev_tokens);
        let full = format!("{pct_str} ({diff_sign}{})", format_tokens_short(abs_diff));
        let text = if full.len() <= max_width {
            full
        } else {
            pct_str
        };
        return (text, color);
    }

    if card.cost <= 1e-9 && cmp.prev_cost <= 1e-9 {
        return ("—".to_string(), theme::dim());
    }
    let Some(pct) = cmp.cost_delta_pct else {
        let full = format!("new (+{})", format_cost(card.cost));
        let text = if full.len() <= max_width {
            full
        } else {
            "new".to_string()
        };
        return (text, theme::yellow());
    };

    let (pct_str, color) = theme::format_pct_delta(pct);
    let usd_sign = if cmp.cost_delta_usd >= 0.0 { "+" } else { "-" };
    let full = format!(
        "{pct_str} ({usd_sign}{})",
        format_cost(cmp.cost_delta_usd.abs())
    );
    let text = if full.len() <= max_width {
        full
    } else {
        pct_str
    };
    (text, color)
}

#[cfg(test)]
mod tests {
    use ratatui::layout::Rect;

    use super::{scope_at, visible_card_areas};
    use crate::tui::app::{Scope, SummaryCardVisibility};

    #[test]
    fn splits_card_area_into_scope_order() {
        let area = Rect::new(4, 2, 80, 7);
        let cards = visible_card_areas(area, SummaryCardVisibility::default());

        assert_eq!(cards[0], (Scope::Today, Rect::new(4, 2, 20, 7)));
        assert_eq!(cards[1], (Scope::Week, Rect::new(24, 2, 20, 7)));
        assert_eq!(cards[2], (Scope::Month, Rect::new(44, 2, 20, 7)));
        assert_eq!(cards[3], (Scope::AllTime, Rect::new(64, 2, 20, 7)));
    }

    #[test]
    fn hit_tests_card_boundaries() {
        let area = Rect::new(0, 1, 80, 7);
        let visibility = SummaryCardVisibility::default();

        assert_eq!(scope_at(area, visibility, 0, 1), Some(Scope::Today));
        assert_eq!(scope_at(area, visibility, 19, 7), Some(Scope::Today));
        assert_eq!(scope_at(area, visibility, 20, 1), Some(Scope::Week));
        assert_eq!(scope_at(area, visibility, 79, 7), Some(Scope::AllTime));
        assert_eq!(scope_at(area, visibility, 80, 7), None);
        assert_eq!(scope_at(area, visibility, 10, 8), None);
    }

    #[test]
    fn hidden_cards_reflow_hit_targets() {
        let mut visibility = SummaryCardVisibility::default();
        visibility.toggle(Scope::Today);

        assert_eq!(
            scope_at(Rect::new(0, 1, 60, 7), visibility, 1, 1),
            Some(Scope::Week)
        );
    }

    #[test]
    fn format_card_delta_handles_increase_decrease_zero_baseline_and_no_cost() {
        use crate::tui::app::{CardComparison, CardData};
        use crate::tui::theme;

        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        theme::set_theme(crate::config::TuiTheme::Dark);

        let up = CardData {
            label: "Today",
            cost: 14.20,
            tokens: 200_000,
            sparkline: Vec::new(),
            trend: 1,
            comparison: Some(CardComparison::compute(14.20, 200_000, 10.00, 100_000)),
        };
        let (txt, color) = super::format_card_delta(&up, false, 30);
        assert_eq!(txt, "+42% (+$4.20)");
        assert_eq!(color, theme::red());

        let down = CardData {
            label: "Today",
            cost: 7.80,
            tokens: 50_000,
            sparkline: Vec::new(),
            trend: -1,
            comparison: Some(CardComparison::compute(7.80, 50_000, 10.00, 100_000)),
        };
        let (txt, color) = super::format_card_delta(&down, false, 30);
        assert_eq!(txt, "-22% (-$2.20)");
        assert_eq!(color, theme::green());

        // Zero baseline -> "new" (no division by zero)
        let fresh = CardData {
            label: "Today",
            cost: 3.50,
            tokens: 50_000,
            sparkline: Vec::new(),
            trend: 1,
            comparison: Some(CardComparison::compute(3.50, 50_000, 0.0, 0)),
        };
        let (txt, color) = super::format_card_delta(&fresh, false, 30);
        assert_eq!(txt, "new (+$3.50)");
        assert_eq!(color, theme::yellow());

        // No prior period (All Time) -> "—"
        let all_time = CardData {
            label: "All Time",
            cost: 100.0,
            tokens: 1_000_000,
            sparkline: Vec::new(),
            trend: 0,
            comparison: None,
        };
        let (txt, color) = super::format_card_delta(&all_time, false, 30);
        assert_eq!(txt, "—");
        assert_eq!(color, theme::dim());

        // --no-cost mode renders token delta
        let (tok_txt, tok_color) = super::format_card_delta(&down, true, 30);
        assert_eq!(tok_txt, "-50% (-50.0K)");
        assert_eq!(tok_color, theme::green());
    }

    #[test]
    fn card_trend_arrows_color_rising_spend_yellow_and_falling_green() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        use crate::tui::app::CardData;
        use crate::tui::theme;

        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        theme::set_theme(crate::config::TuiTheme::Dark);

        let rising = CardData {
            label: "Today",
            cost: 12.0,
            tokens: 100_000,
            sparkline: Vec::new(),
            trend: 1,
            comparison: None,
        };
        let falling = CardData {
            trend: -1,
            ..rising.clone()
        };
        let opts = super::CardRenderOpts {
            active: false,
            hovered: false,
            show_sparklines: false,
            show_compare: false,
            no_cost: false,
        };
        let scale = crate::render::CostScale::Daily { budget: None };
        let mut terminal = Terminal::new(TestBackend::new(40, 6)).unwrap();
        terminal
            .draw(|f| {
                super::render_card(f, Rect::new(0, 0, 20, 6), &rising, scale, opts);
                super::render_card(f, Rect::new(20, 0, 20, 6), &falling, scale, opts);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let up_cell = (0_u16..20)
            .find_map(|x| (buf[(x, 1)].symbol() == "↑").then_some(&buf[(x, 1)]))
            .expect("rising trend symbol");
        let down_cell = (20_u16..40)
            .find_map(|x| (buf[(x, 1)].symbol() == "↓").then_some(&buf[(x, 1)]))
            .expect("falling trend symbol");
        assert_eq!(up_cell.fg, theme::yellow());
        assert_eq!(down_cell.fg, theme::green());
    }
}
