use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::config::Config;
use crate::tui::app::App;
use crate::tui::hit::{block_top_title_area, rect_contains, surface_pill_hover_style, LineBuilder};
use crate::tui::settings_state::{
    field_line_indices, total_content_lines, SettingField, SettingsFooterButton, SettingsState,
};
use crate::tui::theme;

/// Actions that a pointer can perform in the settings overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseAction {
    HoverField(Option<usize>),
    HoverFooter(Option<SettingsFooterButton>),
    HoverClose(bool),
    ActivateField(usize),
    ActivateFieldPrev(usize),
    ScrollUp,
    ScrollDown,
    ReviewSave,
    ConfirmSave,
    CancelSave,
    ConfirmDiscard,
    CancelDiscard,
    EditApply,
    EditCancel,
    EditToggle,
    Discard,
    Close,
}

#[derive(Debug, Clone, Copy)]
struct SettingsLayout {
    popup: Rect,
    inner: Rect,
    content: Rect,
    footer: Rect,
    scroll_offset: usize,
}

/// Height (in lines) available for the scrollable settings content viewport.
#[must_use]
pub(crate) fn content_height(area: Rect, state: &SettingsState) -> usize {
    usize::from(settings_layout(area, state).content.height)
}

/// Render the settings overlay as a centered popup.
#[allow(clippy::too_many_lines)]
pub fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let state = &app.settings_state;

    let layout = settings_layout(area, state);
    let popup_area = layout.popup;

    // Clear the area behind the popup
    frame.render_widget(Clear, popup_area);

    let surface_header = theme::surface_header();
    let dim_on_surface = Style::default().fg(theme::dim()).bg(theme::surface());
    let fg_on_surface = Style::default().fg(theme::fg()).bg(theme::surface());

    let mut title_spans = if state.confirming_discard {
        vec![Span::styled(
            " Discard unsaved changes? ",
            Style::default()
                .fg(theme::yellow())
                .bg(theme::surface())
                .add_modifier(Modifier::BOLD),
        )]
    } else if state.confirming_save {
        vec![Span::styled(" Save changes? ", surface_header)]
    } else if state.unsaved {
        vec![
            Span::styled(" Settings ", surface_header),
            Span::styled(
                "[modified] ",
                Style::default()
                    .fg(theme::yellow())
                    .bg(theme::surface())
                    .add_modifier(Modifier::BOLD),
            ),
        ]
    } else {
        vec![Span::styled(" Settings ", surface_header)]
    };

    let total_lines = total_content_lines();
    let visible_lines = usize::from(layout.content.height);
    if visible_lines > 0 && total_lines > visible_lines {
        let first = layout.scroll_offset + 1;
        let last = (layout.scroll_offset + visible_lines).min(total_lines);
        title_spans.push(Span::styled(
            format!("({first}–{last}/{total_lines}) "),
            dim_on_surface,
        ));
    }

    let close_hovered = state.hovered_close.then_some(());
    let close_line = build_close_control().into_line(close_hovered.as_ref(), Alignment::Right);

    let mut block = Block::default()
        .title(Line::from(title_spans))
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(
            Style::default()
                .fg(if state.unsaved || state.confirming_discard {
                    theme::yellow()
                } else {
                    theme::accent()
                })
                .bg(theme::surface()),
        )
        .style(theme::card());
    if popup_area.width >= 20 {
        block = block.title_top(close_line);
    }

    let inner = layout.inner;
    frame.render_widget(block, popup_area);

    // Build the content lines
    let mut lines: Vec<Line> = Vec::with_capacity(SettingField::COUNT + 10);

    let config_path = Config::config_path();
    let source_label = if config_path.exists() {
        "saved configuration"
    } else {
        "built-in defaults (file will be created on save)"
    };
    lines.push(Line::from(Span::styled(
        format!("  Source: {source_label}"),
        dim_on_surface,
    )));
    lines.push(Line::from(Span::styled(
        format!("  Path: {}", config_path.display()),
        dim_on_surface,
    )));
    lines.push(Line::from(""));

    for (idx, field) in SettingField::ALL.iter().enumerate() {
        // Section header
        if let Some(header) = field.section_header() {
            if idx > 0 {
                lines.push(Line::from(""));
            }
            lines.push(Line::from(Span::styled(
                format!("  {header}"),
                surface_header,
            )));
        }

        let is_selected = idx == state.selected;
        let is_hovered = !is_selected && state.hovered_field == Some(idx);
        let value_str = if state.editing && is_selected {
            // Show edit buffer with cursor
            format!("{}|", state.edit_buffer)
        } else {
            field.display_value(&state.draft)
        };

        // Format the value display based on field type
        let value_display = if field.is_bool() {
            let on = value_str == "Yes";
            if on { "[x]" } else { "[ ]" }.to_string()
        } else if field.is_enum() && is_selected {
            format!("<  {value_str}  >")
        } else {
            value_str
        };

        let label = field.label();

        // Calculate padding for right-aligned value using Unicode display widths
        let inner_width = inner.width as usize;
        let label_part = format!("  {label}");
        let label_width = Span::raw(&label_part).width();
        let value_width = Span::raw(&value_display).width();
        let padding = inner_width
            .saturating_sub(label_width)
            .saturating_sub(value_width)
            .saturating_sub(2); // right margin

        let line = if is_selected {
            let bg = theme::accent_dim();
            Line::from(vec![
                Span::styled(
                    label_part,
                    Style::default()
                        .fg(theme::selection_fg())
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ".repeat(padding), Style::default().bg(bg)),
                Span::styled(
                    value_display,
                    Style::default()
                        .fg(if state.editing {
                            theme::selection_edit_fg()
                        } else {
                            theme::selection_fg()
                        })
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  ", Style::default().bg(bg)),
            ])
        } else if is_hovered {
            let bg = theme::surface_hover();
            Line::from(vec![
                Span::styled(
                    label_part,
                    Style::default()
                        .fg(theme::fg_bright())
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ".repeat(padding), Style::default().bg(bg)),
                Span::styled(
                    value_display,
                    Style::default()
                        .fg(theme::fg_bright())
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  ", Style::default().bg(bg)),
            ])
        } else {
            Line::from(vec![
                Span::styled(label_part, dim_on_surface),
                Span::styled(" ".repeat(padding), Style::default().bg(theme::surface())),
                Span::styled(value_display, fg_on_surface),
                Span::styled("  ", Style::default().bg(theme::surface())),
            ])
        };

        lines.push(line);
    }

    #[allow(clippy::cast_possible_truncation)]
    let paragraph = Paragraph::new(lines)
        .style(theme::card())
        .scroll((layout.scroll_offset as u16, 0));
    frame.render_widget(paragraph, layout.content);

    // Pinned 1-line status/description row + interactive key hints in footer
    let info_line = pinned_footer_info_line(state);
    let footer_builders = footer_line_builders(state);
    let mut footer_lines: Vec<Line> = Vec::with_capacity(footer_builders.len() + 1);
    footer_lines.push(info_line);
    footer_lines.extend(
        footer_builders
            .into_iter()
            .map(|builder| builder.into_line(state.hovered_footer.as_ref(), Alignment::Left)),
    );
    let footer_paragraph = Paragraph::new(footer_lines).style(theme::card());
    frame.render_widget(footer_paragraph, layout.footer);
}

fn pinned_footer_info_line(state: &SettingsState) -> Line<'static> {
    if let Some((msg, _)) = &state.flash_message {
        let lower = msg.to_ascii_lowercase();
        let is_err = lower.contains("failed")
            || lower.contains("must")
            || lower.contains("invalid")
            || lower.contains("at least");
        let color = if is_err { theme::red() } else { theme::green() };
        return Line::from(Span::styled(
            format!("  {msg}"),
            Style::default()
                .fg(color)
                .bg(theme::surface())
                .add_modifier(Modifier::BOLD),
        ));
    }
    Line::from(Span::styled(
        format!("  {}", state.current_field().description()),
        Style::default().fg(theme::dim()).bg(theme::surface()),
    ))
}

fn build_close_control() -> LineBuilder<()> {
    let base = Style::default().fg(theme::dim()).bg(theme::surface());
    let hover = surface_pill_hover_style(base);
    let mut builder = LineBuilder::new();
    builder.push_raw(" ", base);
    builder.push_action("[×]", base, hover, ());
    builder.push_raw(" ", base);
    builder
}

fn footer_line_builders(state: &SettingsState) -> Vec<LineBuilder<SettingsFooterButton>> {
    let mut rows = Vec::new();
    let key_style = theme::status_key();
    let desc_style = theme::card_secondary();
    let warn_desc = Style::default().fg(theme::yellow()).bg(theme::surface());

    if state.confirming_discard {
        let mut r0 = LineBuilder::new();
        r0.push_raw("  ", desc_style);
        r0.push_action(
            "Y/Enter: Discard",
            warn_desc.add_modifier(Modifier::BOLD),
            surface_pill_hover_style(key_style),
            SettingsFooterButton::ConfirmDiscard,
        );
        r0.push_raw("  ", desc_style);
        r0.push_action(
            "N/Esc: Keep editing",
            key_style,
            surface_pill_hover_style(key_style),
            SettingsFooterButton::CancelDiscard,
        );
        rows.push(r0);
    } else if state.confirming_save {
        let mut r0 = LineBuilder::new();
        r0.push_raw("  ", desc_style);
        r0.push_action(
            "Y/Enter: Confirm save",
            key_style,
            surface_pill_hover_style(key_style),
            SettingsFooterButton::ConfirmSave,
        );
        r0.push_raw("  ", desc_style);
        r0.push_action(
            "N/Esc: Cancel",
            key_style,
            surface_pill_hover_style(key_style),
            SettingsFooterButton::CancelSave,
        );
        rows.push(r0);
    } else if state.unsaved {
        let mut r0 = LineBuilder::new();
        r0.push_raw("  ", desc_style);
        r0.push_action(
            "s / Ctrl+S: Save",
            warn_desc.add_modifier(Modifier::BOLD),
            surface_pill_hover_style(key_style),
            SettingsFooterButton::ReviewSave,
        );
        r0.push_raw("  ", desc_style);
        r0.push_action(
            "Esc: Discard",
            key_style,
            surface_pill_hover_style(key_style),
            SettingsFooterButton::Discard,
        );
        rows.push(r0);
    }

    let mut nav = LineBuilder::new();
    if state.editing {
        nav.push_raw("  ", desc_style);
        nav.push_action(
            "Enter: Apply",
            key_style,
            surface_pill_hover_style(key_style),
            SettingsFooterButton::EditApply,
        );
        nav.push_raw("  ", desc_style);
        nav.push_action(
            "Esc: Cancel",
            key_style,
            surface_pill_hover_style(key_style),
            SettingsFooterButton::EditCancel,
        );
    } else {
        nav.push_raw("  \u{2191}\u{2193}", key_style);
        nav.push_raw(": Navigate  ", desc_style);
        nav.push_action(
            "Enter: Edit/Toggle",
            key_style,
            surface_pill_hover_style(key_style),
            SettingsFooterButton::EditToggle,
        );
        nav.push_raw("  * Restart required", desc_style);
    }
    rows.push(nav);

    if !state.unsaved && !state.confirming_save && !state.confirming_discard {
        let mut close_row = LineBuilder::new();
        close_row.push_raw("  ", desc_style);
        close_row.push_action(
            "Esc: Close",
            key_style,
            surface_pill_hover_style(key_style),
            SettingsFooterButton::Close,
        );
        rows.push(close_row);
    }

    rows
}

const fn dismiss_action(state: &SettingsState) -> MouseAction {
    if state.confirming_discard {
        MouseAction::CancelDiscard
    } else if state.confirming_save {
        MouseAction::CancelSave
    } else if state.editing {
        MouseAction::EditCancel
    } else if state.unsaved {
        MouseAction::Discard
    } else {
        MouseAction::Close
    }
}

/// Translate a pointer event into a settings action using the exact same geometry
/// and `LineBuilder` spans as the renderer. Pointer movement updates hover state
/// without mutating selection or jumping scroll.
#[must_use]
pub(crate) fn mouse_action(area: Rect, app: &App, event: MouseEvent) -> Option<MouseAction> {
    let state = &app.settings_state;
    if matches!(event.kind, MouseEventKind::Down(MouseButton::Right)) {
        return Some(dismiss_action(state));
    }
    let layout = settings_layout(area, state);

    // Top-right [×] close control on the border
    if layout.popup.width >= 20 && event.row == layout.popup.y {
        let close_hit = build_close_control().hit_at(
            block_top_title_area(layout.popup),
            Alignment::Right,
            event.column,
            event.row,
        );
        if close_hit.is_some() {
            return match event.kind {
                MouseEventKind::Moved => Some(MouseAction::HoverClose(true)),
                MouseEventKind::Down(MouseButton::Left) => Some(MouseAction::Close),
                _ => None,
            };
        }
    }

    if let Some(btn) = footer_button_at(layout, state, event.column, event.row) {
        return match event.kind {
            MouseEventKind::Moved => Some(MouseAction::HoverFooter(Some(btn))),
            MouseEventKind::Down(MouseButton::Left) => Some(match btn {
                SettingsFooterButton::ConfirmSave => MouseAction::ConfirmSave,
                SettingsFooterButton::CancelSave => MouseAction::CancelSave,
                SettingsFooterButton::ConfirmDiscard => MouseAction::ConfirmDiscard,
                SettingsFooterButton::CancelDiscard => MouseAction::CancelDiscard,
                SettingsFooterButton::ReviewSave => MouseAction::ReviewSave,
                SettingsFooterButton::Discard => MouseAction::Discard,
                SettingsFooterButton::EditApply => MouseAction::EditApply,
                SettingsFooterButton::EditCancel => MouseAction::EditCancel,
                SettingsFooterButton::EditToggle => MouseAction::EditToggle,
                SettingsFooterButton::Close => MouseAction::Close,
            }),
            _ => None,
        };
    }

    if let Some(field_idx) = field_at(layout, event.column, event.row) {
        return match event.kind {
            MouseEventKind::Moved => {
                if state.confirming_save || state.confirming_discard || state.editing {
                    Some(MouseAction::HoverField(None))
                } else {
                    Some(MouseAction::HoverField(Some(field_idx)))
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let field = SettingField::ALL[field_idx];
                if field_idx == state.selected && field.is_enum() && !state.editing {
                    let value_display = format!("<  {}  >", field.display_value(&state.draft));
                    let label_w = Span::raw(format!("  {}", field.label())).width();
                    let val_w = Span::raw(&value_display).width();
                    let padding = usize::from(layout.inner.width)
                        .saturating_sub(label_w)
                        .saturating_sub(val_w)
                        .saturating_sub(2);
                    let left_arrow_x = layout
                        .inner
                        .x
                        .saturating_add(u16::try_from(label_w + padding).unwrap_or(u16::MAX));
                    if event.column <= left_arrow_x.saturating_add(1) {
                        return Some(MouseAction::ActivateFieldPrev(field_idx));
                    }
                }
                Some(MouseAction::ActivateField(field_idx))
            }
            MouseEventKind::ScrollUp => Some(MouseAction::ScrollUp),
            MouseEventKind::ScrollDown => Some(MouseAction::ScrollDown),
            _ => None,
        };
    }

    if rect_contains(layout.content, event.column, event.row) {
        return match event.kind {
            MouseEventKind::Moved => Some(MouseAction::HoverField(None)),
            MouseEventKind::ScrollUp => Some(MouseAction::ScrollUp),
            MouseEventKind::ScrollDown => Some(MouseAction::ScrollDown),
            _ => None,
        };
    }

    if matches!(event.kind, MouseEventKind::Down(MouseButton::Left))
        && !rect_contains(layout.popup, event.column, event.row)
    {
        return Some(dismiss_action(state));
    }

    match event.kind {
        MouseEventKind::Moved => Some(MouseAction::HoverField(None)),
        _ => None,
    }
}

fn footer_button_at(
    layout: SettingsLayout,
    state: &SettingsState,
    column: u16,
    row: u16,
) -> Option<SettingsFooterButton> {
    if !rect_contains(layout.footer, column, row) {
        return None;
    }
    let rel_row = usize::from(row.saturating_sub(layout.footer.y));
    let builder_idx = rel_row.checked_sub(1)?;
    let builders = footer_line_builders(state);
    let builder = builders.get(builder_idx)?;
    let row_area = Rect::new(layout.footer.x, row, layout.footer.width, 1);
    builder.hit_at(row_area, Alignment::Left, column, row)
}

fn settings_layout(area: Rect, state: &SettingsState) -> SettingsLayout {
    let popup_width = area.width.min(80);
    let popup_height = area.height.min(32);
    let popup_area = centered_rect(popup_width, popup_height, area);
    let inner = Rect::new(
        popup_area.x.saturating_add(1),
        popup_area.y.saturating_add(1),
        popup_area.width.saturating_sub(2),
        popup_area.height.saturating_sub(2),
    );
    let footer_height: u16 = if state.unsaved || state.confirming_save || state.confirming_discard {
        4
    } else {
        3
    };
    let content_height = inner.height.saturating_sub(footer_height);
    let content = Rect::new(inner.x, inner.y, inner.width, content_height);
    let footer = Rect::new(
        inner.x,
        inner.y.saturating_add(content_height),
        inner.width,
        footer_height,
    );
    let max_scroll = state.max_scroll_offset(usize::from(content_height));
    let scroll_offset = state.scroll_offset.min(max_scroll);

    SettingsLayout {
        popup: popup_area,
        inner,
        content,
        footer,
        scroll_offset,
    }
}

fn field_at(layout: SettingsLayout, column: u16, row: u16) -> Option<usize> {
    if !rect_contains(layout.content, column, row) {
        return None;
    }
    let line = layout.scroll_offset + usize::from(row.saturating_sub(layout.content.y));
    field_line_indices().iter().position(|index| *index == line)
}

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let [popup_area] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(
            Layout::vertical([Constraint::Length(height)])
                .flex(Flex::Center)
                .areas::<1>(area)[0],
        );
    popup_area
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui::Terminal;

    use super::*;
    use crate::tui::app::{App, Scope};

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn visible_field_rows_resolve_and_headers_do_not() {
        let layout = SettingsLayout {
            popup: Rect::default(),
            inner: Rect::default(),
            content: Rect::new(5, 4, 30, 6),
            footer: Rect::new(5, 10, 30, 2),
            scroll_offset: field_line_indices()[0],
        };

        assert_eq!(field_at(layout, 6, 4), Some(0));
        assert_eq!(field_at(layout, 6, 5), None);
        assert_eq!(field_at(layout, 4, 4), None);
    }

    #[test]
    fn scroll_offset_resolves_later_fields() {
        let indices = field_line_indices();
        let layout = SettingsLayout {
            popup: Rect::default(),
            inner: Rect::default(),
            content: Rect::new(0, 0, 20, 4),
            footer: Rect::new(0, 4, 20, 2),
            scroll_offset: indices[indices.len() - 1],
        };

        assert_eq!(field_at(layout, 10, 0), Some(indices.len() - 1));
        assert_eq!(field_at(layout, 21, 0), None);
    }

    #[test]
    fn footer_clicks_map_exactly_to_rendered_buttons_without_midpoint_inversion() {
        let area = Rect::new(0, 0, 100, 34);
        let mut app = App::from_records_for_test(Config::default(), Scope::Today, Vec::new());
        app.show_settings = true;

        // Clean state: footer row 0 = pinned description, row 2 = Esc: Close
        let mut term = Terminal::new(TestBackend::new(100, 34)).expect("term");
        term.draw(|f| render(f, &app)).expect("draw");
        let buf = term.backend().buffer();
        let layout = settings_layout(area, &app.settings_state);
        let desc_row_str: String = (layout.footer.x..layout.footer.x + layout.footer.width)
            .map(|x| buf[(x, layout.footer.y)].symbol())
            .collect();
        assert!(desc_row_str.contains(app.settings_state.current_field().description()));
        let close_row = layout.footer.y + 2;
        let line_str: String = (layout.footer.x..layout.footer.x + layout.footer.width)
            .map(|x| buf[(x, close_row)].symbol())
            .collect();
        let close_col = layout.footer.x
            + u16::try_from(line_str.find("Esc: Close").expect("Esc: Close rendered")).unwrap();
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    close_col,
                    close_row
                ),
            ),
            Some(MouseAction::Close)
        );

        // Unsaved state: footer row 1 has both s / Ctrl+S: Save and Esc: Discard
        app.settings_state.unsaved = true;
        term.draw(|f| render(f, &app)).expect("draw unsaved");
        let buf = term.backend().buffer();
        let layout = settings_layout(area, &app.settings_state);
        let unsaved_row = layout.footer.y + 1;
        let row_str: String = (layout.footer.x..layout.footer.x + layout.footer.width)
            .map(|x| buf[(x, unsaved_row)].symbol())
            .collect();
        let review_col = layout.footer.x
            + u16::try_from(row_str.find("s / Ctrl+S: Save").expect("review rendered")).unwrap()
            + 2;
        let discard_col = layout.footer.x
            + u16::try_from(row_str.find("Esc: Discard").expect("discard rendered")).unwrap()
            + 2;
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    review_col,
                    unsaved_row
                ),
            ),
            Some(MouseAction::ReviewSave)
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    discard_col,
                    unsaved_row
                ),
            ),
            Some(MouseAction::Discard)
        );

        // Confirming save state: footer row 1 has Confirm save / Cancel
        app.settings_state.confirming_save = true;
        term.draw(|f| render(f, &app)).expect("draw confirming");
        let buf = term.backend().buffer();
        let layout = settings_layout(area, &app.settings_state);
        let confirm_row = layout.footer.y + 1;
        let row_str: String = (layout.footer.x..layout.footer.x + layout.footer.width)
            .map(|x| buf[(x, confirm_row)].symbol())
            .collect();
        let confirm_col = layout.footer.x
            + u16::try_from(row_str.find("Y/Enter: Confirm save").expect("confirm")).unwrap()
            + 2;
        let cancel_col = layout.footer.x
            + u16::try_from(row_str.find("N/Esc: Cancel").expect("cancel")).unwrap()
            + 2;
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    confirm_col,
                    confirm_row
                ),
            ),
            Some(MouseAction::ConfirmSave)
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    cancel_col,
                    confirm_row
                ),
            ),
            Some(MouseAction::CancelSave)
        );

        // Confirming discard state: Y/Enter: Discard / N/Esc: Keep editing on footer row 1
        app.settings_state.confirming_save = false;
        app.settings_state.confirming_discard = true;
        term.draw(|f| render(f, &app))
            .expect("draw discard confirm");
        let buf = term.backend().buffer();
        let layout = settings_layout(area, &app.settings_state);
        let discard_row = layout.footer.y + 1;
        let drow_str: String = (layout.footer.x..layout.footer.x + layout.footer.width)
            .map(|x| buf[(x, discard_row)].symbol())
            .collect();
        let yes_col = layout.footer.x
            + u16::try_from(drow_str.find("Y/Enter: Discard").expect("discard yes")).unwrap()
            + 2;
        let no_col = layout.footer.x
            + u16::try_from(drow_str.find("N/Esc: Keep editing").expect("discard no")).unwrap()
            + 2;
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    yes_col,
                    discard_row
                ),
            ),
            Some(MouseAction::ConfirmDiscard)
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), no_col, discard_row),
            ),
            Some(MouseAction::CancelDiscard)
        );
    }

    #[test]
    fn mouse_hover_never_mutates_selection_or_jumps_scroll() {
        let area = Rect::new(0, 0, 80, 24);
        let mut app = App::from_records_for_test(Config::default(), Scope::Today, Vec::new());
        app.show_settings = true;
        let layout = settings_layout(area, &app.settings_state);
        let bottom_row = (layout.content.y..layout.content.y + layout.content.height)
            .rev()
            .find(|&row| field_at(layout, layout.content.x + 5, row).is_some())
            .expect("visible field row near bottom of settings viewport");
        let hover_event = mouse(MouseEventKind::Moved, layout.content.x + 5, bottom_row);
        let before_sel = app.settings_state.selected;
        let before_scroll = app.settings_state.scroll_offset;

        let action = mouse_action(area, &app, hover_event);
        assert!(matches!(action, Some(MouseAction::HoverField(Some(_)))));
        assert!(app.handle_event(&crate::tui::event::Event::Mouse(hover_event), area));
        assert_eq!(app.settings_state.selected, before_sel);
        assert_eq!(app.settings_state.scroll_offset, before_scroll);
    }

    #[test]
    fn blocked_hover_suppressed_prev_enum_arrow_and_outside_right_click_close() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let area = Rect::new(0, 0, 100, 34);
        let mut app = App::from_records_for_test(Config::default(), Scope::Today, Vec::new());
        app.show_settings = true;
        app.settings_state.selected = SettingField::ALL
            .iter()
            .position(|&f| f == SettingField::Theme)
            .expect("Theme field");
        let layout = settings_layout(area, &app.settings_state);

        let mut terminal = Terminal::new(TestBackend::new(100, 34)).unwrap();
        terminal.draw(|f| render(f, &app)).unwrap();
        let buf = terminal.backend().buffer();

        let (arrow_x, arrow_y, field_idx) = (layout.content.y
            ..layout.content.y + layout.content.height)
            .find_map(|y| {
                let row_idx = field_at(layout, layout.content.x + 4, y)?;
                (layout.content.x..layout.content.x + layout.content.width)
                    .find_map(|x| (buf[(x, y)].symbol() == "<").then_some((x, y, row_idx)))
            })
            .expect("rendered backward enum arrow");

        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), arrow_x, arrow_y),
            ),
            Some(MouseAction::ActivateFieldPrev(field_idx))
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(MouseEventKind::Down(MouseButton::Left), 0, 0)
            ),
            Some(MouseAction::Close)
        );
        assert_eq!(
            mouse_action(
                area,
                &app,
                mouse(
                    MouseEventKind::Down(MouseButton::Right),
                    layout.popup.x + 2,
                    layout.popup.y + 2,
                ),
            ),
            Some(MouseAction::Close)
        );

        app.settings_state.confirming_save = true;
        assert_eq!(
            mouse_action(area, &app, mouse(MouseEventKind::Moved, arrow_x, arrow_y)),
            Some(MouseAction::HoverField(None))
        );

        app.settings_state.confirming_save = false;
        app.settings_state.confirming_discard = true;
        assert_eq!(
            mouse_action(area, &app, mouse(MouseEventKind::Moved, arrow_x, arrow_y)),
            Some(MouseAction::HoverField(None))
        );

        app.settings_state.confirming_discard = false;
        app.settings_state.editing = true;
        assert_eq!(
            mouse_action(area, &app, mouse(MouseEventKind::Moved, arrow_x, arrow_y)),
            Some(MouseAction::HoverField(None))
        );
    }

    #[test]
    fn settings_scroll_indicator_and_pinned_flash_stay_visible_when_scrolled() {
        let _guard = theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let short = Rect::new(0, 0, 80, 20);
        let mut app = App::from_records_for_test(Config::default(), Scope::Today, Vec::new());
        app.show_settings = true;
        let layout = settings_layout(short, &app.settings_state);
        let max_scroll = app
            .settings_state
            .max_scroll_offset(usize::from(layout.content.height));
        assert!(max_scroll > 0);
        app.settings_state.scroll_offset = max_scroll;
        app.settings_state.flash_message = Some(("Saved!".to_string(), std::time::Instant::now()));

        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal.draw(|f| render(f, &app)).unwrap();
        let buf = terminal.backend().buffer();
        let title_row: String = (layout.popup.x..layout.popup.x + layout.popup.width)
            .map(|x| buf[(x, layout.popup.y)].symbol())
            .collect();
        assert!(
            title_row.contains(&format!(
                "/{}",
                crate::tui::settings_state::total_content_lines()
            )),
            "{title_row}"
        );
        let flash_row: String = (layout.footer.x..layout.footer.x + layout.footer.width)
            .map(|x| buf[(x, layout.footer.y)].symbol())
            .collect();
        assert!(flash_row.contains("Saved!"), "{flash_row}");
    }
}
