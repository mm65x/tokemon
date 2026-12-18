use chrono::{Datelike, Duration, NaiveDate};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::tui::app::{App, Scope};
use crate::tui::hit::{block_top_title_area, rect_contains, surface_pill_hover_style, LineBuilder};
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
    ThisWeek,
    Last7Days,
    Last14Days,
    Last30Days,
    ThisMonth,
    LastMonth,
    AllTime,
}

impl DatePreset {
    pub const ALL: [Self; 9] = [
        Self::Today,
        Self::Yesterday,
        Self::ThisWeek,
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
            Self::ThisWeek => "This Week",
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
            Self::ThisWeek => {
                let offset = i64::from(today.weekday().num_days_from_monday());
                (today - Duration::days(offset), today)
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

/// Interactive footer button targets inside the date range picker modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DateRangeFooterButton {
    ClearRange,
    Scope(Scope),
    Close,
    EditNextOrApply,
    EditDone,
}

/// Pointer actions inside the date range picker modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseAction {
    HoverItem(Option<usize>),
    HoverFooter(Option<DateRangeFooterButton>),
    HoverClose(bool),
    SelectPreset(usize),
    FocusInput(usize),
    ApplyCustom,
    ClearRange,
    SelectScope(Scope),
    EditNextOrApply,
    EditDone,
    ScrollUp,
    ScrollDown,
    Close,
}

/// Interactive state for the Date Range Picker modal.
#[derive(Debug, Clone, Default)]
pub struct DateRangeState {
    /// Selected row: `0..8` = presets, `8` = Since input, `9` = Until input, `10` = Apply button.
    pub selected: usize,
    /// Independent vertical scroll offset (lines) when the terminal is short.
    pub scroll_offset: usize,
    /// Row item currently under the mouse pointer, if any.
    pub hovered_item: Option<usize>,
    /// Footer button currently under the mouse pointer, if any.
    pub(crate) hovered_footer: Option<DateRangeFooterButton>,
    /// Whether the top-right `[×]` close button is hovered.
    pub hovered_close: bool,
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
            scroll_offset: 0,
            hovered_item: None,
            hovered_footer: None,
            hovered_close: false,
            editing: false,
            since_input: since.format("%Y-%m-%d").to_string(),
            until_input: until.format("%Y-%m-%d").to_string(),
        }
    }

    pub fn ensure_selected_visible(&mut self, visible_rows: usize) {
        if visible_rows == 0 {
            return;
        }
        let line = item_line_index(self.selected);
        if line < self.scroll_offset {
            self.scroll_offset = line;
        } else if line >= self.scroll_offset.saturating_add(visible_rows) {
            self.scroll_offset = line.saturating_add(1).saturating_sub(visible_rows);
        }
    }

    pub fn clear_hover(&mut self) {
        self.hovered_item = None;
        self.hovered_footer = None;
        self.hovered_close = false;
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

#[derive(Debug, Clone, Copy)]
struct DateRangeLayout {
    popup: Rect,
    inner: Rect,
    body: Rect,
    footer: Rect,
    scroll: usize,
}

const PRESET_COUNT: usize = DatePreset::ALL.len();
const TOTAL_BODY_LINES: usize = PRESET_COUNT + 7;

#[must_use]
const fn item_line_index(item: usize) -> usize {
    if item < PRESET_COUNT {
        1 + item
    } else {
        3 + item
    }
}

#[must_use]
const fn line_to_item(line: usize) -> Option<usize> {
    if line >= 1 && line <= PRESET_COUNT {
        Some(line - 1)
    } else if line == DateRangeState::SINCE_INDEX + 3 {
        Some(DateRangeState::SINCE_INDEX)
    } else if line == DateRangeState::UNTIL_INDEX + 3 {
        Some(DateRangeState::UNTIL_INDEX)
    } else if line == DateRangeState::APPLY_INDEX + 3 {
        Some(DateRangeState::APPLY_INDEX)
    } else {
        None
    }
}

fn modal_layout(area: Rect, state: &DateRangeState) -> DateRangeLayout {
    let popup_width = area.width.min(62).max(area.width.min(40));
    let popup_height = area.height.min(21);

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
    let chunks = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner);
    let visible = usize::from(chunks[0].height);
    let max_scroll = TOTAL_BODY_LINES.saturating_sub(visible);
    let scroll = state.scroll_offset.min(max_scroll);

    DateRangeLayout {
        popup: popup_area,
        inner,
        body: chunks[0],
        footer: chunks[1],
        scroll,
    }
}

/// Visible body line capacity for `area`, used by keyboard navigation.
#[must_use]
pub(crate) fn visible_body_rows(area: Rect) -> usize {
    usize::from(modal_layout(area, &DateRangeState::default()).body.height)
}

/// Maximum valid scroll offset for `area`.
#[must_use]
pub(crate) fn max_scroll_offset(area: Rect) -> usize {
    TOTAL_BODY_LINES.saturating_sub(visible_body_rows(area))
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

fn build_footer_line(state: &DateRangeState) -> LineBuilder<DateRangeFooterButton> {
    let key = theme::status_key();
    let desc = theme::status_bar();
    let hover = surface_pill_hover_style(key);
    let mut b = LineBuilder::new();
    if state.editing {
        let enter_label = if state.selected == DateRangeState::SINCE_INDEX {
            "Enter next"
        } else {
            "Enter apply"
        };
        b.push_raw(" ", desc);
        b.push_raw("Type", key);
        b.push_raw(" YYYY-MM-DD  ", desc);
        b.push_raw("Tab/↑↓", key);
        b.push_raw(" field  ", desc);
        b.push_action(
            enter_label,
            key,
            hover,
            DateRangeFooterButton::EditNextOrApply,
        );
        b.push_raw("  ", desc);
        b.push_action("Esc done", key, hover, DateRangeFooterButton::EditDone);
    } else {
        b.push_raw(" ", desc);
        b.push_raw("j/k", key);
        b.push_raw(" move  ", desc);
        b.push_raw("Enter", key);
        b.push_raw(" pick  ", desc);
        b.push_action("r clear", key, hover, DateRangeFooterButton::ClearRange);
        b.push_raw("  ", desc);
        b.push_action("t", key, hover, DateRangeFooterButton::Scope(Scope::Today));
        b.push_raw("/", desc);
        b.push_action("w", key, hover, DateRangeFooterButton::Scope(Scope::Week));
        b.push_raw("/", desc);
        b.push_action("m", key, hover, DateRangeFooterButton::Scope(Scope::Month));
        b.push_raw("/", desc);
        b.push_action(
            "a",
            key,
            hover,
            DateRangeFooterButton::Scope(Scope::AllTime),
        );
        b.push_raw("  ", desc);
        b.push_action("d/Esc close", key, hover, DateRangeFooterButton::Close);
    }
    b
}

/// Render the centered Date Range Picker modal overlay.
#[allow(clippy::too_many_lines)]
pub fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let state = &app.date_range_state;
    let today = crate::timestamp::today_in(app.config.timezone);
    let layout = modal_layout(area, state);
    let popup_area = layout.popup;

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

    let close_hovered = state.hovered_close.then_some(());
    let mut block = Block::default()
        .title(Span::styled(title, theme::surface_header()))
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(border_color).bg(theme::surface()))
        .style(theme::card());
    if popup_area.width >= 20 {
        block = block
            .title_top(build_close_control().into_line(close_hovered.as_ref(), Alignment::Right));
    }

    let inner = layout.inner;
    frame.render_widget(block, popup_area);

    if inner.height < 4 || inner.width < 24 {
        return;
    }

    let inner_w = usize::from(inner.width);
    let mut lines: Vec<Line> = Vec::with_capacity(TOTAL_BODY_LINES);

    lines.push(Line::from(Span::styled(
        "  Presets",
        theme::surface_header(),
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
            RowSelection::for_index(idx, state, false),
            if is_active {
                RowTone::Accent
            } else {
                RowTone::Normal
            },
        ));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  Custom Range (YYYY-MM-DD)",
        theme::surface_header(),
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
        RowSelection::for_index(DateRangeState::SINCE_INDEX, state, true),
        RowTone::Normal,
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
        RowSelection::for_index(DateRangeState::UNTIL_INDEX, state, true),
        RowTone::Normal,
    ));

    // Apply row
    let validation = state.validation();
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
        RowSelection::for_index(DateRangeState::APPLY_INDEX, state, false),
        if validation.is_ok() {
            RowTone::Accent
        } else {
            RowTone::Normal
        },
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

    let visible = usize::from(layout.body.height);
    let visible_lines: Vec<Line> = lines
        .into_iter()
        .skip(layout.scroll)
        .take(visible)
        .collect();
    frame.render_widget(Paragraph::new(visible_lines), layout.body);

    let footer = build_footer_line(state).into_line(state.hovered_footer.as_ref(), Alignment::Left);
    frame.render_widget(Paragraph::new(footer), layout.footer);
}

const fn dismiss_action(state: &DateRangeState) -> MouseAction {
    if state.editing {
        MouseAction::EditDone
    } else {
        MouseAction::Close
    }
}

/// Translate a pointer event into a date range modal action.
#[must_use]
pub(crate) fn mouse_action(area: Rect, app: &App, event: MouseEvent) -> Option<MouseAction> {
    let state = &app.date_range_state;
    if matches!(event.kind, MouseEventKind::Down(MouseButton::Right)) {
        return Some(dismiss_action(state));
    }
    let layout = modal_layout(area, state);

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

    if layout.inner.height >= 4 && layout.inner.width >= 24 {
        if let Some(btn) =
            build_footer_line(state).hit_at(layout.footer, Alignment::Left, event.column, event.row)
        {
            return match event.kind {
                MouseEventKind::Moved => Some(MouseAction::HoverFooter(Some(btn))),
                MouseEventKind::Down(MouseButton::Left) => Some(match btn {
                    DateRangeFooterButton::ClearRange => MouseAction::ClearRange,
                    DateRangeFooterButton::Scope(s) => MouseAction::SelectScope(s),
                    DateRangeFooterButton::Close => MouseAction::Close,
                    DateRangeFooterButton::EditNextOrApply => MouseAction::EditNextOrApply,
                    DateRangeFooterButton::EditDone => MouseAction::EditDone,
                }),
                _ => None,
            };
        }

        if rect_contains(layout.body, event.column, event.row) {
            let line = layout.scroll + usize::from(event.row.saturating_sub(layout.body.y));
            let item = line_to_item(line);
            return match event.kind {
                MouseEventKind::Moved => Some(MouseAction::HoverItem(item)),
                MouseEventKind::Down(MouseButton::Left) => item.map(|idx| {
                    if idx < DatePreset::ALL.len() {
                        MouseAction::SelectPreset(idx)
                    } else if idx == DateRangeState::SINCE_INDEX
                        || idx == DateRangeState::UNTIL_INDEX
                    {
                        MouseAction::FocusInput(idx)
                    } else {
                        MouseAction::ApplyCustom
                    }
                }),
                MouseEventKind::ScrollUp => Some(MouseAction::ScrollUp),
                MouseEventKind::ScrollDown => Some(MouseAction::ScrollDown),
                _ => None,
            };
        }
    }

    if matches!(event.kind, MouseEventKind::Down(MouseButton::Left))
        && !rect_contains(layout.popup, event.column, event.row)
    {
        return Some(dismiss_action(state));
    }

    match event.kind {
        MouseEventKind::Moved => Some(MouseAction::HoverItem(None)),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum RowTone {
    Normal,
    Accent,
}

#[derive(Clone, Copy)]
enum RowSelection {
    None,
    Hovered,
    Selected,
    Editing,
}

impl RowSelection {
    #[must_use]
    fn for_index(idx: usize, state: &DateRangeState, editable: bool) -> Self {
        if state.selected == idx {
            if editable && state.editing {
                Self::Editing
            } else {
                Self::Selected
            }
        } else if state.hovered_item == Some(idx) {
            Self::Hovered
        } else {
            Self::None
        }
    }
}

fn styled_row(
    left: &str,
    right: &str,
    padding: usize,
    selection: RowSelection,
    tone: RowTone,
) -> Line<'static> {
    let accent = matches!(tone, RowTone::Accent);
    match selection {
        RowSelection::Selected | RowSelection::Editing => {
            let bg = theme::accent_dim();
            let right_fg = if matches!(selection, RowSelection::Editing) {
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
        }
        RowSelection::Hovered => {
            let bg = theme::surface_hover();
            let left_fg = if accent {
                theme::cyan()
            } else {
                theme::fg_bright()
            };
            Line::from(vec![
                Span::styled(
                    left.to_string(),
                    Style::default()
                        .fg(left_fg)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ".repeat(padding), Style::default().bg(bg)),
                Span::styled(
                    right.to_string(),
                    Style::default()
                        .fg(theme::fg_bright())
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  ", Style::default().bg(bg)),
            ])
        }
        RowSelection::None => {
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
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyModifiers;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;
    use crate::config::Config;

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

        // 2026-03-15 is Sunday -> This Week is Mon 2026-03-09 .. Sun 2026-03-15 (7 days)
        let tw = DatePreset::ThisWeek.resolve(today);
        assert_eq!(tw.since, NaiveDate::from_ymd_opt(2026, 3, 9).unwrap());
        assert_eq!(tw.until, today);
        assert_eq!(tw.span_days(), 7);
        // Wednesday 2026-03-11 -> Mon 2026-03-09 .. Wed 2026-03-11 (3 days)
        let wed = NaiveDate::from_ymd_opt(2026, 3, 11).unwrap();
        let tw_mid = DatePreset::ThisWeek.resolve(wed);
        assert_eq!(tw_mid.since, NaiveDate::from_ymd_opt(2026, 3, 9).unwrap());
        assert_eq!(tw_mid.until, wed);
        assert_eq!(tw_mid.span_days(), 3);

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
            ..DateRangeState::default()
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

    #[test]
    fn date_range_mouse_clicks_presets_footer_scopes_and_close() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut app = App::new_sample(&Config::default(), Scope::Month);
        app.show_date_range = true;
        let area = Rect::new(0, 0, 100, 30);
        let layout = modal_layout(area, &app.date_range_state);

        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| render(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let top_row: String = (0..100)
            .map(|x| buf[(x, layout.popup.y)].symbol())
            .collect();
        let footer_row: String = (0..100)
            .map(|x| buf[(x, layout.footer.y)].symbol())
            .collect();

        let col_of = |s: &str, needle: &str| {
            let idx = s.find(needle).unwrap();
            u16::try_from(s[..idx].chars().count()).unwrap()
        };
        let close_x = col_of(&top_row, "[×]") + 1;
        let clear_x = col_of(&footer_row, "r clear") + 1;
        let today_x = col_of(&footer_row, "t/w/m/a");
        let close_footer_x = col_of(&footer_row, "d/Esc close") + 1;

        let clk = |x, y| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            mouse_action(area, &app, clk(close_x, layout.popup.y)),
            Some(MouseAction::Close)
        );
        assert_eq!(
            mouse_action(area, &app, clk(clear_x, layout.footer.y)),
            Some(MouseAction::ClearRange)
        );
        assert_eq!(
            mouse_action(area, &app, clk(today_x, layout.footer.y)),
            Some(MouseAction::SelectScope(Scope::Today))
        );
        assert_eq!(
            mouse_action(area, &app, clk(close_footer_x, layout.footer.y)),
            Some(MouseAction::Close)
        );
        assert_eq!(
            mouse_action(area, &app, clk(layout.body.x + 3, layout.body.y)),
            None
        );
        assert_eq!(
            mouse_action(area, &app, clk(layout.body.x + 3, layout.body.y + 1)),
            Some(MouseAction::SelectPreset(0))
        );
    }

    #[test]
    fn outside_left_click_and_right_click_close_date_range() {
        let mut app = App::new_sample(&Config::default(), Scope::Today);
        app.show_date_range = true;
        let area = Rect::new(0, 0, 100, 30);
        let layout = modal_layout(area, &app.date_range_state);
        let left_outside = crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        let right_inside = crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Right),
            column: layout.popup.x + 2,
            row: layout.popup.y + 2,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        assert_eq!(
            mouse_action(area, &app, left_outside),
            Some(MouseAction::Close)
        );
        assert_eq!(
            mouse_action(area, &app, right_inside),
            Some(MouseAction::Close)
        );
    }
}
