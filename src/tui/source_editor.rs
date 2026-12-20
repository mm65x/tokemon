//! Guided editor for read-only, user-defined JSONL sources.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph};
use ratatui::Frame;

use crate::source::custom::{self, CustomSourceDefinition};
use crate::source::Source;
use crate::tui::event::Event;
use crate::tui::hit::{block_top_title_area, surface_pill_hover_style, LineBuilder};
use crate::tui::theme;

const FIELD_COUNT: usize = 18;

#[derive(Clone, Copy)]
enum Field {
    Name,
    DisplayName,
    Roots,
    Extension,
    MaxDepth,
    Format,
    Provider,
    ModelPrefix,
    Timestamp,
    Model,
    InputTokens,
    OutputTokens,
    CacheRead,
    CacheWrite,
    Thinking,
    Session,
    Message,
    Request,
}

const FIELDS: [(Field, &str); FIELD_COUNT] = [
    (Field::Name, "Name"),
    (Field::DisplayName, "Display name"),
    (Field::Roots, "Roots (comma-separated)"),
    (Field::Extension, "File extension"),
    (Field::MaxDepth, "Maximum depth"),
    (Field::Format, "Format"),
    (Field::Provider, "Provider override"),
    (Field::ModelPrefix, "Model prefix"),
    (Field::Timestamp, "Timestamp path"),
    (Field::Model, "Model path"),
    (Field::InputTokens, "Input tokens path"),
    (Field::OutputTokens, "Output tokens path"),
    (Field::CacheRead, "Cache read path"),
    (Field::CacheWrite, "Cache write path"),
    (Field::Thinking, "Thinking path"),
    (Field::Session, "Session path"),
    (Field::Message, "Message path"),
    (Field::Request, "Request path"),
];

struct Entry {
    path: Option<PathBuf>,
    definition: CustomSourceDefinition,
}

/// Interactive source-definition editor state.
pub struct State {
    entries: Vec<Entry>,
    selected_source: usize,
    selected_field: usize,
    sources_scroll: usize,
    fields_scroll: usize,
    hovered_source: Option<usize>,
    hovered_field: Option<usize>,
    hovered_close: bool,
    editing: bool,
    buffer: String,
    status: Option<String>,
    should_quit: bool,
}

impl State {
    /// Load saved definitions, or start with one generic template.
    #[must_use]
    pub fn new() -> Self {
        let mut entries: Vec<Entry> = custom::load_definitions()
            .into_iter()
            .map(|(path, definition)| Entry {
                path: Some(path),
                definition,
            })
            .collect();
        entries.sort_by(|a, b| a.definition.name.cmp(&b.definition.name));
        if entries.is_empty() {
            entries.push(generic_entry());
        }
        Self {
            entries,
            selected_source: 0,
            selected_field: 0,
            sources_scroll: 0,
            fields_scroll: 0,
            hovered_source: None,
            hovered_field: None,
            hovered_close: false,
            editing: false,
            buffer: String::new(),
            status: Some("Press n for a template, t to test, s to save".to_string()),
            should_quit: false,
        }
    }

    /// Whether the editor requested termination.
    #[must_use]
    pub const fn should_quit(&self) -> bool {
        self.should_quit
    }

    /// Handle one input or timer event.
    pub fn handle_event(&mut self, event: &Event, area: Rect) {
        match event {
            Event::Key(key) => {
                self.hovered_source = None;
                self.hovered_field = None;
                self.hovered_close = false;
                self.handle_key(*key, area);
            }
            Event::Mouse(mouse) => self.handle_mouse(*mouse, area),
            Event::Resize(_, _) => {
                self.hovered_source = None;
                self.hovered_field = None;
                self.hovered_close = false;
                self.clamp_scrolls(area);
            }
            Event::Tick
            | Event::DataChanged
            | Event::Warning(_)
            | Event::UpdateCheckFinished { .. }
            | Event::QuotaUpdated(_) => {}
        }
    }

    fn clamp_scrolls(&mut self, area: Rect) {
        let layout = editor_layout(area);
        let src_h = usize::from(layout.sources_inner.height).max(1);
        let fld_h = usize::from(layout.fields_inner.height).max(1);
        self.sources_scroll = self
            .sources_scroll
            .min(self.entries.len().saturating_sub(src_h));
        self.fields_scroll = self.fields_scroll.min(FIELD_COUNT.saturating_sub(fld_h));
    }

    fn ensure_selection_visible(&mut self, area: Rect) {
        let layout = editor_layout(area);
        let src_h = usize::from(layout.sources_inner.height);
        if src_h > 0 {
            if self.selected_source < self.sources_scroll {
                self.sources_scroll = self.selected_source;
            } else if self.selected_source >= self.sources_scroll.saturating_add(src_h) {
                self.sources_scroll = self.selected_source.saturating_add(1).saturating_sub(src_h);
            }
        }
        let fld_h = usize::from(layout.fields_inner.height);
        if fld_h > 0 {
            if self.selected_field < self.fields_scroll {
                self.fields_scroll = self.selected_field;
            } else if self.selected_field >= self.fields_scroll.saturating_add(fld_h) {
                self.fields_scroll = self.selected_field.saturating_add(1).saturating_sub(fld_h);
            }
        }
        self.clamp_scrolls(area);
    }

    fn handle_key(&mut self, key: KeyEvent, area: Rect) {
        if self.editing {
            match key.code {
                KeyCode::Enter => self.finish_edit(),
                KeyCode::Esc => {
                    self.editing = false;
                    self.buffer.clear();
                }
                KeyCode::Backspace => {
                    self.buffer.pop();
                }
                KeyCode::Char(c) => self.buffer.push(c),
                _ => {}
            }
            return;
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected_field = self.selected_field.saturating_sub(1);
                self.ensure_selection_visible(area);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected_field = (self.selected_field + 1).min(FIELD_COUNT - 1);
                self.ensure_selection_visible(area);
            }
            KeyCode::Tab => {
                self.selected_field = (self.selected_field + 1) % FIELD_COUNT;
                self.ensure_selection_visible(area);
            }
            KeyCode::Left | KeyCode::Char('[') => {
                self.select_previous_source();
                self.ensure_selection_visible(area);
            }
            KeyCode::Right | KeyCode::Char(']') => {
                self.select_next_source();
                self.ensure_selection_visible(area);
            }
            KeyCode::Enter => self.begin_edit(),
            KeyCode::Char('n') => {
                self.add_template(false);
                self.ensure_selection_visible(area);
            }
            KeyCode::Char('N') => {
                self.add_template(true);
                self.ensure_selection_visible(area);
            }
            KeyCode::Char('t') => self.test_current(),
            KeyCode::Char('s') => self.save_current(),
            KeyCode::Char('d') => {
                self.delete_current();
                self.ensure_selection_visible(area);
            }
            _ => {}
        }
    }

    fn handle_mouse(&mut self, event: MouseEvent, area: Rect) {
        let layout = editor_layout(area);
        let close_hit = layout.popup.width >= 16
            && event.row == layout.popup.y
            && build_close_control()
                .hit_at(
                    block_top_title_area(layout.popup),
                    Alignment::Right,
                    event.column,
                    event.row,
                )
                .is_some();

        match event.kind {
            MouseEventKind::Moved => {
                self.handle_mouse_move(layout, event.column, event.row, close_hit);
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if self.editing {
                    self.editing = false;
                    self.buffer.clear();
                } else {
                    self.should_quit = true;
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.handle_mouse_click(layout, event.column, event.row, close_hit, area);
            }
            MouseEventKind::ScrollUp => {
                if contains(layout.sources_outer, event.column, event.row) {
                    self.sources_scroll = self.sources_scroll.saturating_sub(1);
                } else if contains(layout.fields_outer, event.column, event.row) {
                    self.fields_scroll = self.fields_scroll.saturating_sub(1);
                }
            }
            MouseEventKind::ScrollDown => {
                if contains(layout.sources_outer, event.column, event.row) {
                    let max = self
                        .entries
                        .len()
                        .saturating_sub(usize::from(layout.sources_inner.height).max(1));
                    self.sources_scroll = self.sources_scroll.saturating_add(1).min(max);
                } else if contains(layout.fields_outer, event.column, event.row) {
                    let max =
                        FIELD_COUNT.saturating_sub(usize::from(layout.fields_inner.height).max(1));
                    self.fields_scroll = self.fields_scroll.saturating_add(1).min(max);
                }
            }
            _ => {}
        }
    }

    fn handle_mouse_move(&mut self, layout: EditorLayout, col: u16, row: u16, close_hit: bool) {
        self.hovered_close = close_hit;
        self.hovered_source = if contains(layout.sources_inner, col, row) {
            let idx = self
                .sources_scroll
                .saturating_add(usize::from(row - layout.sources_inner.y));
            (idx < self.entries.len()).then_some(idx)
        } else {
            None
        };
        self.hovered_field = if contains(layout.fields_inner, col, row) {
            let idx = self
                .fields_scroll
                .saturating_add(usize::from(row - layout.fields_inner.y));
            (idx < FIELD_COUNT).then_some(idx)
        } else {
            None
        };
    }

    fn handle_mouse_click(
        &mut self,
        layout: EditorLayout,
        col: u16,
        row: u16,
        close_hit: bool,
        area: Rect,
    ) {
        if close_hit || !contains(layout.popup, col, row) {
            if self.editing && !close_hit {
                self.editing = false;
                self.buffer.clear();
            } else {
                self.editing = false;
                self.buffer.clear();
                self.should_quit = true;
            }
            return;
        }
        if contains(layout.sources_inner, col, row) {
            let idx = self
                .sources_scroll
                .saturating_add(usize::from(row - layout.sources_inner.y));
            if idx < self.entries.len() {
                if self.editing {
                    self.editing = false;
                    self.buffer.clear();
                }
                self.selected_source = idx;
                self.selected_field = 0;
                self.ensure_selection_visible(area);
            }
        } else if contains(layout.fields_inner, col, row) {
            let idx = self
                .fields_scroll
                .saturating_add(usize::from(row - layout.fields_inner.y));
            if idx < FIELD_COUNT {
                if self.editing && idx != self.selected_field {
                    self.finish_edit();
                }
                self.selected_field = idx;
                self.ensure_selection_visible(area);
                self.begin_edit();
            }
        }
    }

    fn current(&self) -> &Entry {
        &self.entries[self.selected_source]
    }

    fn current_mut(&mut self) -> &mut Entry {
        &mut self.entries[self.selected_source]
    }

    fn begin_edit(&mut self) {
        self.buffer = field_value(&self.current().definition, FIELDS[self.selected_field].0);
        self.editing = true;
    }

    fn finish_edit(&mut self) {
        let field = FIELDS[self.selected_field].0;
        let buffer = std::mem::take(&mut self.buffer);
        match set_field(&mut self.current_mut().definition, field, &buffer) {
            Ok(()) => self.status = Some("Edited; press s to validate and save".to_string()),
            Err(error) => self.status = Some(error.to_string()),
        }
        self.editing = false;
    }

    fn add_template(&mut self, nested: bool) {
        let mut entry = generic_entry();
        let suffix = self.entries.len() + 1;
        entry.definition.name = format!("new-source-{suffix}");
        entry.definition.display_name = Some(if nested {
            "Nested usage source".to_string()
        } else {
            "JSONL source".to_string()
        });
        if nested {
            entry.definition.input_tokens = "usage.input".to_string();
            entry.definition.output_tokens = "usage.output".to_string();
            entry.definition.cache_read_tokens = "usage.cached".to_string();
        }
        self.entries.push(entry);
        self.selected_source = self.entries.len() - 1;
        self.selected_field = 0;
        self.status = Some("Template added; edit its fields and press s to save".to_string());
    }

    fn select_previous_source(&mut self) {
        self.selected_source = self.selected_source.saturating_sub(1);
    }

    fn select_next_source(&mut self) {
        self.selected_source = (self.selected_source + 1).min(self.entries.len() - 1);
    }

    fn test_current(&mut self) {
        match custom::CustomSource::from_definition(self.current().definition.clone()) {
            Ok(source) => {
                let files = source.discover_files();
                let records = files
                    .first()
                    .and_then(|file| source.parse_file(file).ok())
                    .map_or(0, |records| records.len());
                self.status = Some(format!(
                    "Valid: {} file(s), {records} record(s) in first file",
                    files.len()
                ));
            }
            Err(error) => self.status = Some(format!("Invalid: {error}")),
        }
    }

    fn save_current(&mut self) {
        let previous_path = self.current().path.clone();
        match custom::save_definition(&self.current().definition) {
            Ok(path) => {
                self.current_mut().path = Some(path.clone());
                let old_path = previous_path.filter(|old_path| old_path != &path);
                self.status = match old_path {
                    Some(old_path) => match custom::remove_definition_file(&old_path) {
                        Ok(()) => Some(format!("Saved {}", path.display())),
                        Err(error) => Some(format!(
                            "Saved {}, but the previous definition remains: {error}",
                            path.display()
                        )),
                    },
                    None => Some(format!("Saved {}", path.display())),
                };
            }
            Err(error) => self.status = Some(format!("Cannot save: {error}")),
        }
    }

    fn delete_current(&mut self) {
        let name = self.current().definition.name.clone();
        if let Some(path) = self.current().path.clone() {
            if let Err(error) = custom::remove_definition_file(&path) {
                self.status = Some(format!("Cannot delete: {error}"));
                return;
            }
        } else if let Err(error) = custom::delete_definition(&name) {
            self.status = Some(format!("Cannot delete: {error}"));
            return;
        }
        if self.entries.len() > 1 {
            self.entries.remove(self.selected_source);
            self.selected_source = self.selected_source.min(self.entries.len() - 1);
        } else {
            self.entries[0] = generic_entry();
        }
        self.status = Some(format!("Deleted {name}"));
    }
}

/// Run the source editor until the user exits.
pub fn run() -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(run_async())
}

async fn run_async() -> anyhow::Result<()> {
    let mut terminal = super::terminal::init()?;
    let mut state = State::new();
    let mut area = Rect::from(terminal.size()?);
    let mut events = super::event::EventHandler::new(std::time::Duration::from_secs(2));
    events.start();

    terminal.draw(|frame| render(frame, &state))?;
    while !state.should_quit() {
        let Some(event) = events.next().await else {
            break;
        };
        if let Event::Resize(width, height) = event {
            area = Rect::new(0, 0, width, height);
        }
        state.handle_event(&event, area);
        terminal.draw(|frame| render(frame, &state))?;
    }
    terminal.finish()?;
    Ok(())
}

/// Render the source editor.
pub fn render(frame: &mut Frame, state: &State) {
    let area = frame.area();
    let layout = editor_layout(area);
    frame.render_widget(Clear, layout.popup);
    let close_hovered = state.hovered_close.then_some(());
    let mut block = Block::default()
        .title(Span::styled(
            " Source configuration ",
            theme::surface_header(),
        ))
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(theme::border())
        .style(theme::card());
    if layout.popup.width >= 16 {
        block = block
            .title_top(build_close_control().into_line(close_hovered.as_ref(), Alignment::Right));
    }
    frame.render_widget(block, layout.popup);

    render_sources_pane(frame, layout, state);
    render_fields_pane(frame, layout, state);

    let status = state.status.as_deref().unwrap_or("");
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(Span::styled(format!(" {status}"), theme::text_dim())),
            Line::from(Span::styled(
                " n/N: template  Enter: edit  t: test  s: save  d: delete  [ ]: source  Esc: close",
                theme::status_key(),
            )),
        ]),
        layout.footer,
    );
}

fn render_sources_pane(frame: &mut Frame, layout: EditorLayout, state: &State) {
    let src_vis = usize::from(layout.sources_inner.height).max(1);
    let src_scroll = state
        .sources_scroll
        .min(state.entries.len().saturating_sub(src_vis));
    let source_items = state
        .entries
        .iter()
        .enumerate()
        .skip(src_scroll)
        .take(src_vis)
        .map(|(index, entry)| {
            let style = if index == state.selected_source {
                Style::default()
                    .fg(theme::selection_fg())
                    .bg(theme::accent_dim())
            } else if state.hovered_source == Some(index) {
                Style::default()
                    .fg(theme::fg_bright())
                    .bg(theme::surface_hover())
            } else {
                theme::text()
            };
            ListItem::new(Line::from(Span::styled(
                format!(
                    " {}",
                    entry
                        .definition
                        .display_name
                        .as_deref()
                        .unwrap_or(&entry.definition.name)
                ),
                style,
            )))
        });
    let sources = List::new(source_items).block(
        Block::default()
            .title(" Sources ")
            .borders(Borders::ALL)
            .border_type(ratatui::widgets::BorderType::Rounded)
            .border_style(theme::border()),
    );
    frame.render_widget(sources, layout.sources_outer);
}

fn render_fields_pane(frame: &mut Frame, layout: EditorLayout, state: &State) {
    let entry = state.current();
    let fld_vis = usize::from(layout.fields_inner.height).max(1);
    let fld_scroll = state.fields_scroll.min(FIELD_COUNT.saturating_sub(fld_vis));
    let field_max_w = usize::from(layout.fields_inner.width);
    let mut lines = Vec::with_capacity(fld_vis);
    for (index, (field, label)) in FIELDS.iter().enumerate().skip(fld_scroll).take(fld_vis) {
        let raw_value = if state.editing && index == state.selected_field {
            format!("{}|", state.buffer)
        } else {
            field_value(&entry.definition, *field)
        };
        let style = if index == state.selected_field {
            Style::default()
                .fg(theme::selection_fg())
                .bg(theme::accent_dim())
        } else if state.hovered_field == Some(index) {
            Style::default()
                .fg(theme::fg_bright())
                .bg(theme::surface_hover())
        } else {
            theme::text()
        };
        let (lbl, val) = clip_field_line(
            label,
            &raw_value,
            state.editing && index == state.selected_field,
            field_max_w,
        );
        lines.push(Line::from(vec![
            Span::styled(lbl, style.add_modifier(ratatui::style::Modifier::BOLD)),
            Span::styled(val, style),
        ]));
    }
    let fields = Paragraph::new(lines).block(
        Block::default()
            .title(" Definition ")
            .borders(Borders::ALL)
            .border_type(ratatui::widgets::BorderType::Rounded)
            .border_style(theme::border()),
    );
    frame.render_widget(fields, layout.fields_outer);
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

fn clip_field_line(label: &str, value: &str, editing: bool, max_w: usize) -> (String, String) {
    let prefix = format!(" {label}: ");
    let prefix_w = prefix.chars().count();
    let val_budget = max_w.saturating_sub(prefix_w);
    if val_budget == 0 {
        return (prefix.chars().take(max_w).collect(), String::new());
    }
    let val_chars: Vec<char> = value.chars().collect();
    if val_chars.len() <= val_budget {
        return (prefix, value.to_string());
    }
    if val_budget == 1 {
        return (prefix, "…".to_string());
    }
    let clipped = if editing {
        let tail: String = val_chars[val_chars.len().saturating_sub(val_budget - 1)..]
            .iter()
            .collect();
        format!("…{tail}")
    } else {
        let head: String = val_chars[..val_budget - 1].iter().collect();
        format!("{head}…")
    };
    (prefix, clipped)
}

fn generic_entry() -> Entry {
    let definition = CustomSourceDefinition {
        name: "new-source".to_string(),
        display_name: Some("JSONL source".to_string()),
        roots: vec!["~/".to_string()],
        ..CustomSourceDefinition::default()
    };
    Entry {
        path: None,
        definition,
    }
}

fn field_value(definition: &CustomSourceDefinition, field: Field) -> String {
    match field {
        Field::Name => definition.name.clone(),
        Field::DisplayName => definition.display_name.clone().unwrap_or_default(),
        Field::Roots => definition.roots.join(", "),
        Field::Extension => definition.extension.clone(),
        Field::MaxDepth => definition.max_depth.to_string(),
        Field::Format => definition.format.clone(),
        Field::Provider => definition.provider.clone().unwrap_or_default(),
        Field::ModelPrefix => definition.model_prefix.clone(),
        Field::Timestamp => definition.timestamp.clone(),
        Field::Model => definition.model.clone(),
        Field::InputTokens => definition.input_tokens.clone(),
        Field::OutputTokens => definition.output_tokens.clone(),
        Field::CacheRead => definition.cache_read_tokens.clone(),
        Field::CacheWrite => definition.cache_creation_tokens.clone(),
        Field::Thinking => definition.thinking_tokens.clone(),
        Field::Session => definition.session_id.clone(),
        Field::Message => definition.message_id.clone(),
        Field::Request => definition.request_id.clone(),
    }
}

fn set_field(
    definition: &mut CustomSourceDefinition,
    field: Field,
    value: &str,
) -> Result<(), &'static str> {
    let value = value.trim();
    match field {
        Field::Name => definition.name = value.to_string(),
        Field::DisplayName => {
            definition.display_name = (!value.is_empty()).then(|| value.to_string());
        }
        Field::Roots => {
            definition.roots = value
                .split(',')
                .map(str::trim)
                .filter(|root| !root.is_empty())
                .map(str::to_string)
                .collect();
        }
        Field::Extension => definition.extension = value.to_string(),
        Field::MaxDepth => {
            definition.max_depth = value
                .parse()
                .map_err(|_| "maximum depth must be a number")?;
        }
        Field::Format => definition.format = value.to_string(),
        Field::Provider => definition.provider = (!value.is_empty()).then(|| value.to_string()),
        Field::ModelPrefix => definition.model_prefix = value.to_string(),
        Field::Timestamp => definition.timestamp = value.to_string(),
        Field::Model => definition.model = value.to_string(),
        Field::InputTokens => definition.input_tokens = value.to_string(),
        Field::OutputTokens => definition.output_tokens = value.to_string(),
        Field::CacheRead => definition.cache_read_tokens = value.to_string(),
        Field::CacheWrite => definition.cache_creation_tokens = value.to_string(),
        Field::Thinking => definition.thinking_tokens = value.to_string(),
        Field::Session => definition.session_id = value.to_string(),
        Field::Message => definition.message_id = value.to_string(),
        Field::Request => definition.request_id = value.to_string(),
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct EditorLayout {
    popup: Rect,
    sources_outer: Rect,
    sources_inner: Rect,
    fields_outer: Rect,
    fields_inner: Rect,
    footer: Rect,
}

fn editor_layout(area: Rect) -> EditorLayout {
    let popup = centered_rect(area);
    let inner = Rect::new(
        popup.x.saturating_add(1),
        popup.y.saturating_add(1),
        popup.width.saturating_sub(2),
        popup.height.saturating_sub(2),
    );
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Length(2)])
        .split(inner);
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(30), Constraint::Percentage(70)])
        .split(vert[0]);
    let sources_inner = Block::default().borders(Borders::ALL).inner(columns[0]);
    let fields_inner = Block::default().borders(Borders::ALL).inner(columns[1]);
    EditorLayout {
        popup,
        sources_outer: columns[0],
        sources_inner,
        fields_outer: columns[1],
        fields_inner,
        footer: vert[1],
    }
}

fn centered_rect(area: Rect) -> Rect {
    let width = area.width.saturating_sub(4).min(110);
    let height = area.height.saturating_sub(2).min(30);
    Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    )
}

fn contains(area: Rect, column: u16, row: u16) -> bool {
    column >= area.x
        && column < area.x.saturating_add(area.width)
        && row >= area.y
        && row < area.y.saturating_add(area.height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_have_valid_default_mappings() {
        let generic = generic_entry();
        assert_eq!(generic.definition.format, "jsonl");
        assert_eq!(generic.definition.input_tokens, "usage.input_tokens");
        assert!(custom::CustomSource::from_definition(generic.definition).is_ok());

        let mut nested = generic_entry();
        nested.definition.input_tokens = "usage.input".to_string();
        nested.definition.output_tokens = "usage.output".to_string();
        assert!(custom::CustomSource::from_definition(nested.definition).is_ok());
    }

    #[test]
    fn editing_roots_and_optional_fields_is_trimmed() {
        let mut definition = CustomSourceDefinition::default();
        set_field(&mut definition, Field::Roots, " /tmp/a, ~/b ").unwrap();
        set_field(&mut definition, Field::Provider, " provider ").unwrap();
        assert_eq!(definition.roots, ["/tmp/a", "~/b"]);
        assert_eq!(definition.provider.as_deref(), Some("provider"));

        set_field(&mut definition, Field::Provider, "").unwrap();
        assert!(definition.provider.is_none());
    }

    #[test]
    fn mouse_interactivity_clipping_scroll_and_close_work() {
        let _guard = crate::tui::theme::TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut state = State {
            entries: vec![generic_entry(), generic_entry(), generic_entry()],
            selected_source: 0,
            selected_field: 0,
            sources_scroll: 0,
            fields_scroll: 0,
            hovered_source: None,
            hovered_field: None,
            hovered_close: false,
            editing: false,
            buffer: String::new(),
            status: None,
            should_quit: false,
        };
        let area = Rect::new(0, 0, 96, 26);
        let layout = editor_layout(area);
        let clk = |kind, column, row| {
            crate::tui::event::Event::Mouse(crossterm::event::MouseEvent {
                kind,
                column,
                row,
                modifiers: crossterm::event::KeyModifiers::NONE,
            })
        };

        // Top border row never shifts source selection; inner row 1 selects source 1; footer does not.
        state.handle_event(
            &clk(
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                layout.sources_outer.x + 2,
                layout.sources_outer.y,
            ),
            area,
        );
        assert_eq!(state.selected_source, 0);
        state.handle_event(
            &clk(
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                layout.sources_inner.x + 2,
                layout.sources_inner.y + 1,
            ),
            area,
        );
        assert_eq!(state.selected_source, 1);
        state.handle_event(
            &clk(
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                layout.footer.x + 2,
                layout.footer.y,
            ),
            area,
        );
        assert_eq!(state.selected_source, 1);

        // Long edited field clips horizontally on a single row with `|` cursor still visible.
        state.selected_field = 2; // Field::Roots
        state.editing = true;
        state.buffer = "/long/path/segment/".repeat(10);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(area.width, area.height))
                .unwrap();
        terminal.draw(|f| render(f, &state)).unwrap();
        let buf = terminal.backend().buffer();
        let roots_row_y = (layout.fields_inner.y
            ..layout.fields_inner.y + layout.fields_inner.height)
            .find(|&y| {
                let row: String = (layout.fields_inner.x
                    ..layout.fields_inner.x + layout.fields_inner.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect();
                row.contains("Roots (comma-separated)")
            })
            .expect("rendered Roots row");
        let roots_row: String = (layout.fields_inner.x
            ..layout.fields_inner.x + layout.fields_inner.width)
            .map(|x| buf[(x, roots_row_y)].symbol())
            .collect();
        let next_row: String = (layout.fields_inner.x
            ..layout.fields_inner.x + layout.fields_inner.width)
            .map(|x| buf[(x, roots_row_y + 1)].symbol())
            .collect();
        assert!(roots_row.contains('|'), "{roots_row}");
        assert!(next_row.contains("File extension"), "{next_row}");

        // Wheel scroll on fields pane scrolls viewport without mutating selection, and right-click closes.
        state.editing = false;
        let compact_area = Rect::new(0, 0, 96, 16);
        let compact_layout = editor_layout(compact_area);
        let before_field = state.selected_field;
        state.handle_event(
            &clk(
                crossterm::event::MouseEventKind::ScrollDown,
                compact_layout.fields_inner.x + 2,
                compact_layout.fields_inner.y + 2,
            ),
            compact_area,
        );
        assert_eq!(state.selected_field, before_field);
        assert_eq!(state.fields_scroll, 1);
        state.handle_event(
            &clk(
                crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Right),
                layout.fields_inner.x + 2,
                layout.fields_inner.y + 2,
            ),
            area,
        );
        assert!(state.should_quit);
    }
}
