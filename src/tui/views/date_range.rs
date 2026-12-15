use chrono::{Datelike, Duration, NaiveDate};
use ratatui::layout::{Constraint, Flex, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::tui::app::App;
use crate::tui::theme;

/// Earliest sentinel date used to represent an unbounded "All Time" range.
const ALL_TIME_SENTINEL: (i32, u32, u32) = (2000, 1, 1);

/// A resolved custom date range applied to the detail table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomDateRange {
    pub since: NaiveDate,
    pub until: NaiveDate,
    pub label: String,
    pub all_time: bool,
    pub preset: Option<DatePreset>,
}

impl CustomDateRange {
    /// Returns `true` if this range represents the unbounded All Time preset.
    #[must_use]
    pub const fn is_all_time(&self) -> bool {
        self.all_time
    }

    /// Inclusive number of calendar days covered by this range.
    #[must_use]
    pub fn span_days(&self) -> i64 {
        (self.until - self.since).num_days().max(0) + 1
    }

    /// Re-resolve relative date presets when the calendar day rolls over.
    ///
    /// Returns `true` when the resolved bounds changed.
    pub fn refresh_for_today(&mut self, today: NaiveDate) -> bool {
        let Some(preset) = self.preset else {
            return false;
        };
        let updated = preset.resolve(today);
        if updated == *self {
            false
        } else {
            *self = updated;
            true
        }
    }

    /// Compact representation suitable for narrow 80-column status bars
    /// (e.g. `2026-12-01..12-15`, `Last 7 days`, or `All Time`).
    #[must_use]
    pub fn compact_badge(&self) -> String {
        if self.all_time {
            "All Time".to_string()
        } else if self.preset.is_some() {
            self.label.clone()
        } else if self.since == self.until {
            self.since.format("%Y-%m-%d").to_string()
        } else if self.since.year() == self.until.year() {
            format!(
                "{}..{}",
                self.since.format("%Y-%m-%d"),
                self.until.format("%m-%d")
            )
        } else {
            format!(
                "{}..{}",
                self.since.format("%Y-%m-%d"),
                self.until.format("%Y-%m-%d")
            )
        }
    }
}

/// Built-in quick date range presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatePreset {
    Today,
    Yesterday,
    Last7Days,
    Last14Days,
    Last30Days,
    ThisMonth,
    LastMonth,
    AllTime,
}

impl DatePreset {
    pub const ALL: [Self; 8] = [
        Self::Today,
        Self::Yesterday,
        Self::Last7Days,
        Self::Last14Days,
        Self::Last30Days,
        Self::ThisMonth,
        Self::LastMonth,
        Self::AllTime,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Yesterday => "Yesterday",
            Self::Last7Days => "Last 7 days",
            Self::Last14Days => "Last 14 days",
            Self::Last30Days => "Last 30 days",
            Self::ThisMonth => "This Month",
            Self::LastMonth => "Last Month",
            Self::AllTime => "All Time",
        }
    }

    /// Resolve this preset relative to `today`.
    #[must_use]
    pub fn resolve(self, today: NaiveDate) -> CustomDateRange {
        let (since, until) = match self {
            Self::Today => (today, today),
            Self::Yesterday => {
                let y = today - Duration::days(1);
                (y, y)
            }
            Self::Last7Days => (today - Duration::days(6), today),
            Self::Last14Days => (today - Duration::days(13), today),
            Self::Last30Days => (today - Duration::days(29), today),
            Self::ThisMonth => (first_of_month(today), today),
            Self::LastMonth => {
                let this_month_start = first_of_month(today);
                let prev_start = previous_month_start(this_month_start);
                let prev_end = this_month_start - Duration::days(1);
                (prev_start, prev_end)
            }
            Self::AllTime => (
                NaiveDate::from_ymd_opt(
                    ALL_TIME_SENTINEL.0,
                    ALL_TIME_SENTINEL.1,
                    ALL_TIME_SENTINEL.2,
                )
                .expect("valid sentinel date"),
                today,
            ),
        };
        CustomDateRange {
            since,
            until,
            label: self.label().to_string(),
            all_time: self == Self::AllTime,
            preset: Some(self),
        }
    }
}

/// First calendar day of the month containing `date`.
#[must_use]
pub fn first_of_month(date: NaiveDate) -> NaiveDate {
    NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date)
}

/// First calendar day of the month preceding `month_start`.
#[must_use]
pub fn previous_month_start(month_start: NaiveDate) -> NaiveDate {
    let (year, month) = if month_start.month() == 1 {
        (month_start.year() - 1, 12)
    } else {
        (month_start.year(), month_start.month() - 1)
    };
    NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(month_start - Duration::days(31))
}

/// Parse and validate custom `since` and `until` YYYY-MM-DD strings.
///
/// # Errors
///
/// Returns a concise inline validation error message when either date is malformed
/// or when `since > until`.
pub fn validate_custom_dates(since_str: &str, until_str: &str) -> Result<CustomDateRange, String> {
    let since_trimmed = since_str.trim();
    let until_trimmed = until_str.trim();

    let since = NaiveDate::parse_from_str(since_trimmed, "%Y-%m-%d")
        .map_err(|_| "Invalid Since date (expected YYYY-MM-DD)".to_string())?;
    let until = NaiveDate::parse_from_str(until_trimmed, "%Y-%m-%d")
        .map_err(|_| "Invalid Until date (expected YYYY-MM-DD)".to_string())?;

    if since > until {
        return Err(format!(
            "Since ({since}) must be on or before Until ({until})"
        ));
    }

    Ok(CustomDateRange {
        since,
        until,
        label: format!("Custom · {since}..{until}"),
        all_time: false,
        preset: None,
    })
}

/// Interactive state for the Date Range Picker modal.
#[derive(Debug, Clone, Default)]
pub struct DateRangeState {
    /// Selected row: `0..8` = presets, `8` = Since input, `9` = Until input, `10` = Apply button.
    pub selected: usize,
    /// Whether the user is actively typing into Since (8) or Until (9).
    pub editing: bool,
    pub since_input: String,
    pub until_input: String,
}

impl DateRangeState {
    pub const SINCE_INDEX: usize = DatePreset::ALL.len();
    pub const UNTIL_INDEX: usize = DatePreset::ALL.len() + 1;
    pub const APPLY_INDEX: usize = DatePreset::ALL.len() + 2;
    pub const ITEM_COUNT: usize = DatePreset::ALL.len() + 3;

    /// Seed the modal inputs from the currently active range or scope bounds.
    #[must_use]
    pub fn seeded(since: NaiveDate, until: NaiveDate) -> Self {
        Self {
            selected: 0,
            editing: false,
            since_input: since.format("%Y-%m-%d").to_string(),
            until_input: until.format("%Y-%m-%d").to_string(),
        }
    }

    /// Return the currently focused editable field (`true` = Since, `false` = Until), if any.
    #[must_use]
    pub fn active_input_mut(&mut self) -> Option<&mut String> {
        match self.selected {
            Self::SINCE_INDEX => Some(&mut self.since_input),
            Self::UNTIL_INDEX => Some(&mut self.until_input),
            _ => None,
        }
    }

    /// Live validation result for the current `since_input` and `until_input`.
    pub fn validation(&self) -> Result<CustomDateRange, String> {
        validate_custom_dates(&self.since_input, &self.until_input)
    }
}

/// Render the centered Date Range Picker modal overlay.
#[allow(clippy::too_many_lines)]
pub fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let state = &app.date_range_state;
    let today = crate::timestamp::today_in(app.config.timezone);

    let popup_width = area.width.min(62).max(area.width.min(40));
    let popup_height = area.height.min(20);

    let [popup_area] = Layout::horizontal([Constraint::Length(popup_width)])
        .flex(Flex::Center)
        .areas(
            Layout::vertical([Constraint::Length(popup_height)])
                .flex(Flex::Center)
                .areas::<1>(area)[0],
        );

    frame.render_widget(Clear, popup_area);

    let title = if let Some(ref range) = app.custom_range {
        format!(" Date Range · {} ", range.label)
    } else {
        " Date Range Picker ".to_string()
    };

    let border_color = if state.editing {
        theme::yellow()
    } else if app.custom_range.is_some() {
        theme::cyan()
    } else {
        theme::accent()
    };

    let block = Block::default()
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

    let inner = block.inner(popup_area);
    frame.render_widget(block, popup_area);

    if inner.height < 4 || inner.width < 24 {
        return;
    }

    let chunks = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner);
    let inner_w = usize::from(inner.width);
    let mut lines: Vec<Line> = Vec::with_capacity(16);

    lines.push(Line::from(Span::styled(
        "  Presets",
        Style::default()
            .fg(theme::cyan())
            .bg(theme::surface())
            .add_modifier(Modifier::BOLD),
    )));

    for (idx, preset) in DatePreset::ALL.iter().enumerate() {
        let resolved = preset.resolve(today);
        let span_preview = if *preset == DatePreset::AllTime {
            "all history".to_string()
        } else if resolved.since == resolved.until {
            resolved.since.format("%Y-%m-%d").to_string()
        } else {
            format!(
                "{} .. {}",
                resolved.since.format("%Y-%m-%d"),
                resolved.until.format("%Y-%m-%d")
            )
        };
        let is_selected = state.selected == idx;
        let is_active = app
            .custom_range
            .as_ref()
            .is_some_and(|r| r.preset == Some(*preset));

        let marker = if is_active { "● " } else { "  " };
        let left = format!("  {marker}{}", preset.label());
        let pad = inner_w
            .saturating_sub(left.chars().count())
            .saturating_sub(span_preview.len())
            .saturating_sub(2);

        lines.push(styled_row(
            &left,
            &span_preview,
            pad,
            is_selected,
            is_active,
            false,
        ));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  Custom Range (YYYY-MM-DD)",
        Style::default()
            .fg(theme::cyan())
            .bg(theme::surface())
            .add_modifier(Modifier::BOLD),
    )));

    // Since input row
    let since_selected = state.selected == DateRangeState::SINCE_INDEX;
    let since_val = if state.editing && since_selected {
        format!("{}|", state.since_input)
    } else {
        state.since_input.clone()
    };
    let since_left = "  Since (YYYY-MM-DD)";
    let since_pad = inner_w
        .saturating_sub(since_left.len())
        .saturating_sub(since_val.len())
        .saturating_sub(2);
    lines.push(styled_row(
        since_left,
        &since_val,
        since_pad,
        since_selected,
        false,
        state.editing && since_selected,
    ));

    // Until input row
    let until_selected = state.selected == DateRangeState::UNTIL_INDEX;
    let until_val = if state.editing && until_selected {
        format!("{}|", state.until_input)
    } else {
        state.until_input.clone()
    };
    let until_left = "  Until (YYYY-MM-DD)";
    let until_pad = inner_w
        .saturating_sub(until_left.len())
        .saturating_sub(until_val.len())
        .saturating_sub(2);
    lines.push(styled_row(
        until_left,
        &until_val,
        until_pad,
        until_selected,
        false,
        state.editing && until_selected,
    ));

    // Apply row
    let validation = state.validation();
    let apply_selected = state.selected == DateRangeState::APPLY_INDEX;
    let apply_left = "  [ Apply Custom Range ]";
    let apply_right = match &validation {
        Ok(range) => format!("{}d", range.span_days()),
        Err(_) => "invalid".to_string(),
    };
    let apply_pad = inner_w
        .saturating_sub(apply_left.len())
        .saturating_sub(apply_right.len())
        .saturating_sub(2);
    lines.push(styled_row(
        apply_left,
        &apply_right,
        apply_pad,
        apply_selected,
        validation.is_ok(),
        false,
    ));

    // Live inline validation message
    let validation_line = match &validation {
        Ok(range) => Line::from(Span::styled(
            format!(
                "  ✓ {} .. {} ({} day{})",
                range.since,
                range.until,
                range.span_days(),
                if range.span_days() == 1 { "" } else { "s" }
            ),
            Style::default().fg(theme::green()).bg(theme::surface()),
        )),
        Err(msg) => Line::from(Span::styled(
            format!("  ✗ {msg}"),
            Style::default()
                .fg(theme::red())
                .bg(theme::surface())
                .add_modifier(Modifier::BOLD),
        )),
    };
    lines.push(validation_line);

    // Scroll if terminal is short
    let visible = usize::from(chunks[0].height);
    let selected_line = match state.selected {
        0..=7 => 1 + state.selected,
        8 => 11,
        9 => 12,
        _ => 13,
    };
    let scroll = if selected_line + 2 >= visible {
        (selected_line + 2)
            .saturating_sub(visible)
            .min(lines.len().saturating_sub(visible))
    } else {
        0
    };
    let visible_lines: Vec<Line> = lines.into_iter().skip(scroll).take(visible).collect();
    frame.render_widget(Paragraph::new(visible_lines), chunks[0]);

    let footer = if state.editing {
        let enter_hint = if state.selected == DateRangeState::SINCE_INDEX {
            " next  "
        } else {
            " apply  "
        };
        Line::from(vec![
            Span::styled(" Type", theme::status_key()),
            Span::styled(" YYYY-MM-DD  ", theme::status_bar()),
            Span::styled("Tab/↑↓", theme::status_key()),
            Span::styled(" field  ", theme::status_bar()),
            Span::styled("Enter", theme::status_key()),
            Span::styled(enter_hint, theme::status_bar()),
            Span::styled("Esc", theme::status_key()),
            Span::styled(" done", theme::status_bar()),
        ])
    } else {
        Line::from(vec![
            Span::styled(" j/k", theme::status_key()),
            Span::styled(" move  ", theme::status_bar()),
            Span::styled("Enter", theme::status_key()),
            Span::styled(" pick/edit  ", theme::status_bar()),
            Span::styled("r/t/w/m/a", theme::status_key()),
            Span::styled(" clear  ", theme::status_bar()),
            Span::styled("d/Esc", theme::status_key()),
            Span::styled(" close", theme::status_bar()),
        ])
    };
    frame.render_widget(Paragraph::new(footer), chunks[1]);
}

fn styled_row(
    left: &str,
    right: &str,
    padding: usize,
    selected: bool,
    accent: bool,
    editing: bool,
) -> Line<'static> {
    if selected {
        let bg = theme::accent_dim();
        let right_fg = if editing {
            theme::selection_edit_fg()
        } else {
            theme::selection_fg()
        };
        Line::from(vec![
            Span::styled(
                left.to_string(),
                Style::default()
                    .fg(theme::selection_fg())
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ".repeat(padding), Style::default().bg(bg)),
            Span::styled(
                right.to_string(),
                Style::default()
                    .fg(right_fg)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  ", Style::default().bg(bg)),
        ])
    } else {
        let left_fg = if accent { theme::cyan() } else { theme::fg() };
        Line::from(vec![
            Span::styled(
                left.to_string(),
                Style::default().fg(left_fg).bg(theme::surface()),
            ),
            Span::styled(" ".repeat(padding), theme::card()),
            Span::styled(
                right.to_string(),
                Style::default().fg(theme::dim()).bg(theme::surface()),
            ),
            Span::styled("  ", theme::card()),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_resolve_exact_calendar_boundaries() {
        // 2026-03-15 -> Last Month is Feb 2026 (28 days)
        let today = NaiveDate::from_ymd_opt(2026, 3, 15).expect("valid date");

        let t = DatePreset::Today.resolve(today);
        assert_eq!((t.since, t.until), (today, today));
        assert_eq!(t.span_days(), 1);

        let y = DatePreset::Yesterday.resolve(today);
        assert_eq!(
            (y.since, y.until),
            (
                NaiveDate::from_ymd_opt(2026, 3, 14).unwrap(),
                NaiveDate::from_ymd_opt(2026, 3, 14).unwrap()
            )
        );

        let l7 = DatePreset::Last7Days.resolve(today);
        assert_eq!(l7.since, NaiveDate::from_ymd_opt(2026, 3, 9).unwrap());
        assert_eq!(l7.until, today);
        assert_eq!(l7.span_days(), 7);

        let l14 = DatePreset::Last14Days.resolve(today);
        assert_eq!(l14.span_days(), 14);

        let l30 = DatePreset::Last30Days.resolve(today);
        assert_eq!(l30.span_days(), 30);

        let tm = DatePreset::ThisMonth.resolve(today);
        assert_eq!(tm.since, NaiveDate::from_ymd_opt(2026, 3, 1).unwrap());
        assert_eq!(tm.until, today);

        let lm = DatePreset::LastMonth.resolve(today);
        assert_eq!(lm.since, NaiveDate::from_ymd_opt(2026, 2, 1).unwrap());
        assert_eq!(lm.until, NaiveDate::from_ymd_opt(2026, 2, 28).unwrap());

        // January -> Last Month wraps to December of prior year
        let jan = NaiveDate::from_ymd_opt(2026, 1, 10).expect("valid date");
        let dec = DatePreset::LastMonth.resolve(jan);
        assert_eq!(dec.since, NaiveDate::from_ymd_opt(2025, 12, 1).unwrap());
        assert_eq!(dec.until, NaiveDate::from_ymd_opt(2025, 12, 31).unwrap());

        let all = DatePreset::AllTime.resolve(today);
        assert!(all.is_all_time());
        assert_eq!(all.preset, Some(DatePreset::AllTime));

        // Explicit historical range starting on 2000-01-01 must NOT be treated as All Time
        let bounded = validate_custom_dates("2000-01-01", "2025-12-31").expect("valid");
        assert!(!bounded.is_all_time());
        assert_eq!(bounded.preset, None);
        assert_eq!(bounded.compact_badge(), "2000-01-01..2025-12-31");

        let same_year = validate_custom_dates("2026-12-01", "2026-12-15").expect("valid");
        assert_eq!(same_year.compact_badge(), "2026-12-01..12-15");
    }

    #[test]
    fn custom_date_validation_accepts_valid_and_rejects_bad_ranges() {
        let ok = validate_custom_dates("2026-12-01", "2026-12-15").expect("valid range");
        assert_eq!(ok.label, "Custom · 2026-12-01..2026-12-15");
        assert_eq!(ok.span_days(), 15);

        let same_day = validate_custom_dates("2026-12-10", "2026-12-10").expect("same day valid");
        assert_eq!(same_day.span_days(), 1);

        let reversed = validate_custom_dates("2026-12-15", "2026-12-01").unwrap_err();
        assert!(reversed.contains("on or before"));

        let bad_since = validate_custom_dates("2026-99-01", "2026-12-15").unwrap_err();
        assert!(bad_since.contains("Invalid Since"));

        let bad_until = validate_custom_dates("2026-12-01", "not-a-date").unwrap_err();
        assert!(bad_until.contains("Invalid Until"));
    }

    #[test]
    fn last_month_handles_leap_year_february() {
        let march_2024 = NaiveDate::from_ymd_opt(2024, 3, 10).expect("valid date");
        let feb_2024 = DatePreset::LastMonth.resolve(march_2024);
        assert_eq!(feb_2024.since, NaiveDate::from_ymd_opt(2024, 2, 1).unwrap());
        assert_eq!(
            feb_2024.until,
            NaiveDate::from_ymd_opt(2024, 2, 29).unwrap()
        );
        assert_eq!(feb_2024.span_days(), 29);
    }

    #[test]
    fn date_range_modal_renders_presets_and_inline_validation() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        use crate::config::Config;
        use crate::tui::app::Scope;
        use crate::tui::views::dashboard;

        let mut app = App::from_records_for_test(Config::default(), Scope::Today, Vec::new());
        app.show_date_range = true;
        app.date_range_state = DateRangeState {
            selected: DateRangeState::SINCE_INDEX,
            editing: true,
            since_input: "2026-12-15".to_string(),
            until_input: "2026-12-01".to_string(),
        };

        let backend = TestBackend::new(100, 32);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| dashboard::render(frame, &app))
            .expect("render invalid date range modal");

        let buf = terminal.backend().buffer();
        let mut rendered = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                rendered.push_str(buf[(x, y)].symbol());
            }
            rendered.push('\n');
        }
        assert!(rendered.contains("Date Range Picker"), "{rendered}");
        assert!(rendered.contains("Last 7 days"), "{rendered}");
        assert!(rendered.contains("Since (YYYY-MM-DD)"), "{rendered}");
        assert!(rendered.contains("must be on or before"), "{rendered}");

        // Valid state renders green check
        app.date_range_state.since_input = "2026-12-01".to_string();
        app.date_range_state.until_input = "2026-12-15".to_string();
        terminal
            .draw(|frame| dashboard::render(frame, &app))
            .expect("render valid date range modal");
        let buf = terminal.backend().buffer();
        let mut rendered_valid = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                rendered_valid.push_str(buf[(x, y)].symbol());
            }
            rendered_valid.push('\n');
        }
        assert!(rendered_valid.contains("15 days"), "{rendered_valid}");
    }
}
