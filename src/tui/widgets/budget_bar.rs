use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;

use crate::config::BudgetConfig;
use crate::render::format_cost;
use crate::tui::app::{App, Scope};
use crate::tui::theme;

/// Minimum terminal height required to display the 1-line budget gauge strip.
pub const MIN_TERMINAL_HEIGHT: u16 = 18;

/// Resolved budget limit and current spending for the active TUI scope.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActiveBudget {
    pub label: &'static str,
    pub spent: f64,
    pub limit: f64,
}

impl ActiveBudget {
    /// Percentage of the budget limit currently consumed (`0.0+`).
    #[must_use]
    pub fn utilization_pct(self) -> f64 {
        utilization_pct(self.spent, self.limit)
    }
}

/// Compute budget utilization percentage (`spent / limit * 100`).
#[must_use]
pub fn utilization_pct(spent: f64, limit: f64) -> f64 {
    if !limit.is_finite() || limit <= 0.0 {
        return 0.0;
    }
    (spent.max(0.0) / limit) * 100.0
}

/// Color-code budget utilization: green (`<70%`), yellow (`70%..90%`), red (`>=90%`).
#[must_use]
pub fn gauge_color(pct: f64) -> Color {
    if pct >= 90.0 {
        theme::red()
    } else if pct >= 70.0 {
        theme::yellow()
    } else {
        theme::green()
    }
}

/// Resolve the configured budget scope, label, and limit for `scope`,
/// falling back to the next configured budget period when `scope` has none.
///
/// Fallback chains:
/// - `Today` -> daily -> weekly -> monthly
/// - `Week` -> weekly -> monthly -> daily
/// - `Month` -> monthly -> weekly -> daily
/// - `AllTime` -> monthly -> weekly -> daily
#[must_use]
pub fn resolve_budget_for_scope(
    budget: &BudgetConfig,
    scope: Scope,
) -> Option<(Scope, &'static str, f64)> {
    let order = match scope {
        Scope::Today => [Scope::Today, Scope::Week, Scope::Month],
        Scope::Week => [Scope::Week, Scope::Month, Scope::Today],
        Scope::Month | Scope::AllTime => [Scope::Month, Scope::Week, Scope::Today],
    };

    order.into_iter().find_map(|candidate_scope| {
        let (label, limit) = match candidate_scope {
            Scope::Today => ("Daily budget", budget.daily?),
            Scope::Week => ("Weekly budget", budget.weekly?),
            Scope::Month => ("Monthly budget", budget.monthly?),
            Scope::AllTime => return None,
        };
        (limit.is_finite() && limit > 0.0).then_some((candidate_scope, label, limit))
    })
}

/// Resolve the configured budget label and limit for `scope` (with fallback).
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub fn limit_for_scope(budget: &BudgetConfig, scope: Scope) -> Option<(&'static str, f64)> {
    resolve_budget_for_scope(budget, scope).map(|(_, label, limit)| (label, limit))
}

/// Return whether a valid budget strip should be shown for `app`.
#[must_use]
pub fn has_active_budget(app: &App) -> bool {
    active_budget(app).is_some()
}

/// Resolve the underlying budget period scope used by [`active_budget`], if any.
#[must_use]
pub fn active_budget_scope(app: &App) -> Option<Scope> {
    if app.config.no_cost {
        return None;
    }
    resolve_budget_for_scope(&app.config.budget, app.scope).map(|(scope, _, _)| scope)
}

/// Resolve the active budget label, current spend, and limit for `app`.
///
/// Returns `None` when `--no-cost` is enabled or no positive finite budget is configured.
#[must_use]
pub fn active_budget(app: &App) -> Option<ActiveBudget> {
    if app.config.no_cost {
        return None;
    }
    let (budget_scope, label, limit) = resolve_budget_for_scope(&app.config.budget, app.scope)?;
    let spent = app.cards[budget_scope.card_index()].cost;
    Some(ActiveBudget {
        label,
        spent,
        limit,
    })
}

/// Format utilization percentage and `$spent / $limit` suffix.
#[must_use]
pub fn format_budget_summary(budget: ActiveBudget) -> String {
    format!(
        "{:.1}%  {} / {}",
        budget.utilization_pct(),
        format_cost(budget.spent),
        format_cost(budget.limit)
    )
}

/// Render the sleek 1-line budget progress gauge strip.
#[cfg_attr(not(test), allow(dead_code))]
pub fn render(frame: &mut Frame, area: Rect, budget: ActiveBudget) {
    render_interactive(frame, area, budget, false);
}

/// Render the sleek 1-line budget progress gauge strip with hover highlight.
pub fn render_interactive(frame: &mut Frame, area: Rect, budget: ActiveBudget, hovered: bool) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    let bg = if hovered {
        theme::surface_hover()
    } else {
        theme::bg()
    };
    let label_style = if hovered {
        Style::default()
            .fg(theme::accent())
            .bg(bg)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        Style::default().fg(theme::dim()).bg(bg)
    };
    let pct = budget.utilization_pct();
    let color = gauge_color(pct);
    let prefix = format!(" {}  ", budget.label);
    let pct_str = format!("{pct:.1}%");
    let amount_str = format!(
        "{} / {}",
        format_cost(budget.spent),
        format_cost(budget.limit)
    );
    let reserve_edit = area.width >= 56;
    let edit_hint = if !reserve_edit {
        " "
    } else if hovered {
        " [Edit] "
    } else {
        "        "
    };
    let suffix_len = 2
        + Span::raw(&pct_str).width()
        + 2
        + Span::raw(&amount_str).width()
        + Span::raw(edit_hint).width();
    let bar_width = usize::from(area.width).saturating_sub(Span::raw(&prefix).width() + suffix_len);

    let line = if bar_width >= 4 {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let filled = ((pct.clamp(0.0, 100.0) / 100.0) * bar_width as f64).round() as usize;
        let filled = filled.min(bar_width);
        let empty = bar_width.saturating_sub(filled);

        let mut spans = vec![
            Span::styled(prefix, label_style),
            Span::styled("█".repeat(filled), Style::default().fg(color).bg(bg)),
            Span::styled(
                "░".repeat(empty),
                Style::default().fg(theme::empty_cell_color()).bg(bg),
            ),
            Span::styled(
                format!("  {pct_str}"),
                Style::default()
                    .fg(color)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  {amount_str}"),
                Style::default().fg(theme::fg()).bg(bg),
            ),
        ];
        if reserve_edit && hovered {
            spans.push(Span::styled(
                edit_hint,
                Style::default()
                    .fg(theme::accent())
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(
                edit_hint,
                Style::default().fg(theme::fg()).bg(bg),
            ));
        }
        Line::from(spans)
    } else {
        Line::from(vec![
            Span::styled(format!(" {}  ", budget.label), label_style),
            Span::styled(
                format_budget_summary(budget),
                Style::default()
                    .fg(color)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
        ])
    };

    if hovered {
        frame.render_widget(
            ratatui::widgets::Block::default().style(Style::default().bg(bg)),
            area,
        );
    }
    frame.render_widget(line, area);
}

/// Return `true` when `(col, row)` falls within the budget bar strip.
#[must_use]
pub(crate) const fn hit_test(area: Rect, col: u16, row: u16) -> bool {
    crate::tui::hit::rect_contains(area, col, row)
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

    #[test]
    fn utilization_and_color_thresholds_match_spec() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!((utilization_pct(0.0, 10.0) - 0.0).abs() < 1e-9);
        assert!((utilization_pct(5.0, 10.0) - 50.0).abs() < 1e-9);
        assert!((utilization_pct(12.5, 10.0) - 125.0).abs() < 1e-9);
        assert!((utilization_pct(5.0, 0.0) - 0.0).abs() < 1e-9);

        assert_eq!(gauge_color(0.0), theme::green());
        assert_eq!(gauge_color(69.9), theme::green());
        assert_eq!(gauge_color(70.0), theme::yellow());
        assert_eq!(gauge_color(89.9), theme::yellow());
        assert_eq!(gauge_color(90.0), theme::red());
        assert_eq!(gauge_color(140.0), theme::red());
    }

    #[test]
    fn limit_resolution_matches_scope_and_fallback_chains() {
        let daily_and_weekly = BudgetConfig {
            daily: Some(15.0),
            weekly: Some(75.0),
            monthly: None,
            workdays_only: false,
        };
        assert_eq!(
            resolve_budget_for_scope(&daily_and_weekly, Scope::Today),
            Some((Scope::Today, "Daily budget", 15.0))
        );
        assert_eq!(
            resolve_budget_for_scope(&daily_and_weekly, Scope::Week),
            Some((Scope::Week, "Weekly budget", 75.0))
        );
        // Month & AllTime fall back: monthly -> weekly -> daily
        assert_eq!(
            resolve_budget_for_scope(&daily_and_weekly, Scope::Month),
            Some((Scope::Week, "Weekly budget", 75.0))
        );
        assert_eq!(
            resolve_budget_for_scope(&daily_and_weekly, Scope::AllTime),
            Some((Scope::Week, "Weekly budget", 75.0))
        );

        let monthly_only = BudgetConfig {
            daily: None,
            weekly: None,
            monthly: Some(250.0),
            workdays_only: false,
        };
        for scope in Scope::ALL {
            assert_eq!(
                resolve_budget_for_scope(&monthly_only, scope),
                Some((Scope::Month, "Monthly budget", 250.0))
            );
        }

        let daily_only = BudgetConfig {
            daily: Some(10.0),
            weekly: None,
            monthly: None,
            workdays_only: false,
        };
        for scope in Scope::ALL {
            assert_eq!(
                limit_for_scope(&daily_only, scope),
                Some(("Daily budget", 10.0))
            );
        }

        let non_positive = BudgetConfig {
            daily: Some(0.0),
            weekly: Some(-5.0),
            monthly: Some(f64::NAN),
            workdays_only: false,
        };
        for scope in Scope::ALL {
            assert_eq!(resolve_budget_for_scope(&non_positive, scope), None);
        }
    }

    #[test]
    fn formats_and_renders_gauge_strip_across_widths() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let budget = ActiveBudget {
            label: "Daily budget",
            spent: 15.0,
            limit: 20.0,
        };
        assert_eq!(format_budget_summary(budget), "75.0%  $15.00 / $20.00");

        for width in [28, 90] {
            let backend = TestBackend::new(width, 1);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    render(frame, area, budget);
                })
                .unwrap();

            if width == 90 {
                let buf = terminal.backend().buffer();
                let rendered: String = buf
                    .content()
                    .iter()
                    .map(ratatui::buffer::Cell::symbol)
                    .collect();
                assert!(rendered.contains("Daily budget"));
                assert!(rendered.contains("75.0%"));
                assert!(rendered.contains("$15.00 / $20.00"));
                assert!(rendered.contains("█"));
                assert!(rendered.contains("░"));
                // Verify yellow color on filled bar cell
                let filled_cell = buf
                    .content()
                    .iter()
                    .find(|cell| cell.symbol() == "█")
                    .expect("bar should contain filled block");
                assert_eq!(filled_cell.fg, theme::yellow());
            }
        }
    }

    #[test]
    fn hover_highlights_surface_and_hit_test_matches() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let budget = ActiveBudget {
            label: "Daily budget",
            spent: 10.0,
            limit: 20.0,
        };
        let area = Rect::new(0, 0, 72, 1);
        let mut terminal = Terminal::new(TestBackend::new(72, 1)).unwrap();
        terminal
            .draw(|f| render_interactive(f, area, budget, true))
            .unwrap();
        let buf = terminal.backend().buffer();
        let row: String = (0..72).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(row.contains("[Edit]"), "{row}");
        assert_eq!(buf[(2, 0)].bg, theme::surface_hover());
        assert!(hit_test(area, 5, 0));
        assert!(!hit_test(area, 5, 1));
    }

    #[test]
    fn multibyte_currency_preserves_display_width_on_budget_bar() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::currency::set_active_from_config(Some("EUR"), Some(0.9), true);
        let budget = ActiveBudget {
            label: "Daily budget",
            spent: 10.0,
            limit: 20.0,
        };
        let area = Rect::new(0, 0, 60, 1);
        let mut terminal = Terminal::new(TestBackend::new(60, 1)).unwrap();
        terminal
            .draw(|f| render_interactive(f, area, budget, false))
            .unwrap();
        let buf = terminal.backend().buffer();
        let row: String = (0..60).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(row.contains("€9.00 / €18.00"), "{row}");
        assert!(row.contains('█') && row.contains('░'), "{row}");
        // Exact display width fill reserves the trailing 8-col `[Edit]` slot cleanly.
        assert_eq!(buf[(51, 0)].symbol(), "0");
        assert!((52..60).all(|x| buf[(x, 0)].symbol() == " "), "{row}");
        let unhovered_bar_cols = row.chars().filter(|&c| c == '█' || c == '░').count();

        terminal
            .draw(|f| render_interactive(f, area, budget, true))
            .unwrap();
        let hovered_buf = terminal.backend().buffer();
        let hovered_row: String = (0..60).map(|x| hovered_buf[(x, 0)].symbol()).collect();
        let hovered_tail: String = (52..60).map(|x| hovered_buf[(x, 0)].symbol()).collect();
        assert_eq!(hovered_buf[(51, 0)].symbol(), "0");
        assert_eq!(hovered_tail, " [Edit] ");
        assert_eq!(
            hovered_row
                .chars()
                .filter(|&c| c == '█' || c == '░')
                .count(),
            unhovered_bar_cols
        );
        crate::currency::reset_to_usd();
    }

    #[test]
    fn active_budget_scope_falls_back_cleanly() {
        let mut cfg = crate::config::Config::default();
        cfg.budget.daily = Some(15.0);
        cfg.budget.weekly = None;
        cfg.budget.monthly = None;
        let daily_only = App::from_records_for_test(cfg.clone(), Scope::AllTime, Vec::new());
        assert_eq!(active_budget_scope(&daily_only), Some(Scope::Today));

        cfg.budget.daily = None;
        let empty = App::from_records_for_test(cfg, Scope::AllTime, Vec::new());
        assert_eq!(active_budget_scope(&empty), None);
    }
}
