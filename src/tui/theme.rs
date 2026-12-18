use std::sync::atomic::{AtomicU8, Ordering};

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::Frame;

use crate::config::TuiTheme;

static ACTIVE_THEME: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
pub(crate) static TEST_THEME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Color palette for a TUI theme preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Palette {
    bg: Color,
    surface: Color,
    surface_hover: Color,
    border: Color,
    dim: Color,
    fg: Color,
    fg_bright: Color,
    accent: Color,
    accent_dim: Color,
    green: Color,
    yellow: Color,
    red: Color,
    cyan: Color,
    purple: Color,
    highlight_green: Color,
    selection_fg: Color,
    selection_edit_fg: Color,
}

const DARK_PALETTE: Palette = Palette {
    bg: Color::Rgb(15, 17, 22),
    surface: Color::Rgb(22, 25, 33),
    surface_hover: Color::Rgb(30, 34, 45),
    border: Color::Rgb(48, 54, 68),
    dim: Color::Rgb(88, 96, 112),
    fg: Color::Rgb(200, 205, 215),
    fg_bright: Color::Rgb(235, 238, 245),
    accent: Color::Rgb(99, 140, 255),
    accent_dim: Color::Rgb(68, 99, 186),
    green: Color::Rgb(80, 200, 120),
    yellow: Color::Rgb(230, 190, 60),
    red: Color::Rgb(235, 85, 85),
    cyan: Color::Rgb(85, 205, 220),
    purple: Color::Rgb(180, 120, 255),
    highlight_green: Color::Rgb(80, 220, 110),
    selection_fg: Color::Rgb(235, 238, 245),
    selection_edit_fg: Color::Rgb(255, 235, 130),
};

const LIGHT_PALETTE: Palette = Palette {
    bg: Color::Rgb(248, 249, 252),
    surface: Color::Rgb(237, 240, 246),
    surface_hover: Color::Rgb(224, 229, 239),
    border: Color::Rgb(190, 198, 212),
    dim: Color::Rgb(105, 115, 132),
    fg: Color::Rgb(35, 41, 54),
    fg_bright: Color::Rgb(15, 19, 28),
    accent: Color::Rgb(37, 99, 235),
    accent_dim: Color::Rgb(56, 94, 184),
    green: Color::Rgb(22, 136, 68),
    yellow: Color::Rgb(176, 118, 0),
    red: Color::Rgb(200, 40, 45),
    cyan: Color::Rgb(12, 125, 152),
    purple: Color::Rgb(118, 56, 196),
    highlight_green: Color::Rgb(18, 158, 76),
    selection_fg: Color::Rgb(248, 249, 252),
    selection_edit_fg: Color::Rgb(255, 240, 140),
};

/// Okabe-Ito-inspired colorblind-safe palette on a high-contrast dark canvas.
const COLORBLIND_PALETTE: Palette = Palette {
    bg: Color::Rgb(15, 17, 22),
    surface: Color::Rgb(22, 26, 34),
    surface_hover: Color::Rgb(32, 37, 48),
    border: Color::Rgb(54, 62, 78),
    dim: Color::Rgb(110, 120, 138),
    fg: Color::Rgb(210, 215, 225),
    fg_bright: Color::Rgb(242, 245, 250),
    accent: Color::Rgb(56, 144, 218),
    accent_dim: Color::Rgb(0, 114, 178),
    green: Color::Rgb(0, 158, 115),
    yellow: Color::Rgb(240, 228, 66),
    red: Color::Rgb(213, 94, 0),
    cyan: Color::Rgb(86, 180, 233),
    purple: Color::Rgb(204, 121, 167),
    highlight_green: Color::Rgb(72, 218, 170),
    selection_fg: Color::Rgb(242, 245, 250),
    selection_edit_fg: Color::Rgb(255, 248, 150),
};

const fn theme_to_u8(theme: TuiTheme) -> u8 {
    match theme {
        TuiTheme::Dark => 0,
        TuiTheme::Light => 1,
        TuiTheme::Colorblind => 2,
    }
}

const fn u8_to_theme(raw: u8) -> TuiTheme {
    match raw {
        1 => TuiTheme::Light,
        2 => TuiTheme::Colorblind,
        _ => TuiTheme::Dark,
    }
}

const fn palette_for(theme: TuiTheme) -> &'static Palette {
    match theme {
        TuiTheme::Dark => &DARK_PALETTE,
        TuiTheme::Light => &LIGHT_PALETTE,
        TuiTheme::Colorblind => &COLORBLIND_PALETTE,
    }
}

/// Set the active TUI theme preset.
pub fn set_theme(theme: TuiTheme) {
    ACTIVE_THEME.store(theme_to_u8(theme), Ordering::Relaxed);
}

/// Return the currently active TUI theme preset.
#[must_use]
pub fn current_theme() -> TuiTheme {
    u8_to_theme(ACTIVE_THEME.load(Ordering::Relaxed))
}

fn active_palette() -> &'static Palette {
    palette_for(current_theme())
}

// ── Base palette accessors ────────────────────────────────────────────────

/// Deep background — the terminal canvas.
#[must_use]
#[allow(dead_code)]
pub fn bg() -> Color {
    active_palette().bg
}

/// Slightly lighter surface for panels / cards.
#[must_use]
pub fn surface() -> Color {
    active_palette().surface
}

/// Slightly lighter surface used for pointer hover feedback.
#[must_use]
pub fn surface_hover() -> Color {
    active_palette().surface_hover
}

/// Border and separator colour.
#[must_use]
pub fn border_color() -> Color {
    active_palette().border
}

/// Subtle text (labels, inactive items).
#[must_use]
pub fn dim() -> Color {
    active_palette().dim
}

/// Normal text.
#[must_use]
pub fn fg() -> Color {
    active_palette().fg
}

/// Bright / emphasized text.
#[must_use]
pub fn fg_bright() -> Color {
    active_palette().fg_bright
}

/// Primary accent — brand / active tab / highlights.
#[must_use]
pub fn accent() -> Color {
    active_palette().accent
}

/// Secondary accent — less prominent highlights.
#[must_use]
pub fn accent_dim() -> Color {
    active_palette().accent_dim
}

/// Success / positive values.
#[must_use]
pub fn green() -> Color {
    active_palette().green
}

/// Warning / moderate values.
#[must_use]
pub fn yellow() -> Color {
    active_palette().yellow
}

/// Error / high values.
#[must_use]
pub fn red() -> Color {
    active_palette().red
}

/// Cyan reserved for active filter indicators.
#[must_use]
#[allow(dead_code)]
pub fn cyan() -> Color {
    active_palette().cyan
}

/// Violet/purple for secondary data series (e.g. thinking tokens, 5th series).
#[must_use]
pub fn purple() -> Color {
    active_palette().purple
}

/// Subtle colour for empty grid cells and chart baselines (higher contrast on Light theme).
#[must_use]
pub fn empty_cell_color() -> Color {
    if current_theme() == TuiTheme::Light {
        dim()
    } else {
        border_color()
    }
}

/// Highlight colour for updated cell text — fades to normal.
#[must_use]
#[allow(dead_code)]
pub fn highlight_green() -> Color {
    active_palette().highlight_green
}

/// High-contrast foreground colour for text on an `accent_dim()` selection band.
#[must_use]
pub fn selection_fg() -> Color {
    active_palette().selection_fg
}

/// High-contrast foreground colour for active edit buffers on an `accent_dim()` selection band.
#[must_use]
pub fn selection_edit_fg() -> Color {
    active_palette().selection_edit_fg
}

// ── Composite styles ──────────────────────────────────────────────────────

/// Default text style.
#[must_use]
pub fn text() -> Style {
    let p = active_palette();
    Style::default().fg(p.fg).bg(p.bg)
}

/// Dimmed / secondary text.
#[must_use]
pub fn text_dim() -> Style {
    let p = active_palette();
    Style::default().fg(p.dim).bg(p.bg)
}

/// Bold bright text.
#[must_use]
pub fn text_bold() -> Style {
    let p = active_palette();
    Style::default()
        .fg(p.fg_bright)
        .bg(p.bg)
        .add_modifier(Modifier::BOLD)
}

/// Header / column label style.
#[must_use]
pub fn header() -> Style {
    let p = active_palette();
    Style::default()
        .fg(p.fg_bright)
        .bg(p.bg)
        .add_modifier(Modifier::BOLD)
}

/// Header / section heading style on elevated `surface()` panels & modals.
#[must_use]
pub fn surface_header() -> Style {
    let p = active_palette();
    Style::default()
        .fg(p.fg_bright)
        .bg(p.surface)
        .add_modifier(Modifier::BOLD)
}

/// Active filter badge style on `surface()` bars and panels.
#[must_use]
pub fn filter_badge() -> Style {
    let p = active_palette();
    Style::default()
        .fg(p.cyan)
        .bg(p.surface)
        .add_modifier(Modifier::BOLD)
}

/// Active filter chip style on the `bg()` canvas.
#[must_use]
#[allow(dead_code)]
pub fn filter_chip() -> Style {
    let p = active_palette();
    Style::default()
        .fg(p.cyan)
        .bg(p.bg)
        .add_modifier(Modifier::BOLD)
}

/// Dim backdrop scrim over `area` before rendering a centered modal overlay.
pub fn render_modal_scrim(frame: &mut Frame, area: Rect) {
    let dim_target = dim();
    let bg_target = bg();
    let buf = frame.buffer_mut();
    for y in area.y..area.y.saturating_add(area.height) {
        for x in area.x..area.x.saturating_add(area.width) {
            if let Some(cell) = buf.cell_mut((x, y)) {
                let fg = match cell.fg {
                    Color::Rgb(..) => lerp_color(cell.fg, dim_target, 0.55),
                    _ => dim_target,
                };
                let bg = match cell.bg {
                    Color::Rgb(..) => lerp_color(cell.bg, bg_target, 0.45),
                    _ => bg_target,
                };
                cell.set_fg(fg);
                cell.set_bg(bg);
                cell.modifier.insert(Modifier::DIM);
            }
        }
    }
}

/// Active tab indicator.
#[must_use]
#[allow(dead_code)]
pub fn tab_active() -> Style {
    let p = active_palette();
    Style::default()
        .fg(p.bg)
        .bg(p.accent)
        .add_modifier(Modifier::BOLD)
}

/// Inactive tab.
#[must_use]
#[allow(dead_code)]
pub fn tab_inactive() -> Style {
    let p = active_palette();
    Style::default().fg(p.dim).bg(p.surface)
}

/// Border style.
#[must_use]
pub fn border() -> Style {
    let p = active_palette();
    Style::default().fg(p.border).bg(p.bg)
}

/// Cost foreground color based on value and time-horizon scale.
#[must_use]
pub fn cost_color_for(cost: f64, scale: crate::render::CostScale) -> Color {
    let theme = current_theme();
    let p = palette_for(theme);
    match theme {
        TuiTheme::Dark => match crate::render::cost_rgb(cost, scale) {
            Some((r, g, b)) => Color::Rgb(r, g, b),
            None => p.dim,
        },
        TuiTheme::Light | TuiTheme::Colorblind => {
            match crate::render::cost_color::cost_severity(cost, scale) {
                None => p.dim,
                Some(t) => {
                    let (low, mid, high) = if theme == TuiTheme::Colorblind {
                        (Color::Rgb(86, 180, 233), p.yellow, p.red)
                    } else {
                        (p.green, p.yellow, p.red)
                    };
                    if t <= 0.5 {
                        lerp_color(low, mid, t * 2.0)
                    } else {
                        lerp_color(mid, high, (t - 0.5) * 2.0)
                    }
                }
            }
        }
    }
}

/// Cost foreground color based on item-level value.
#[must_use]
#[allow(dead_code)]
pub fn cost_color(cost: f64) -> Color {
    cost_color_for(cost, crate::render::CostScale::Item)
}

/// Token foreground color based on value (dim for zeros).
#[must_use]
pub fn tokens_color(n: u64) -> Color {
    let p = active_palette();
    if n == 0 {
        p.dim
    } else {
        p.fg
    }
}

/// Surface panel style (for cards).
#[must_use]
pub fn card() -> Style {
    let p = active_palette();
    Style::default().fg(p.fg).bg(p.surface)
}

/// Card title / label.
#[must_use]
pub fn card_label() -> Style {
    let p = active_palette();
    Style::default()
        .fg(p.dim)
        .bg(p.surface)
        .add_modifier(Modifier::BOLD)
}

/// Card value (large number).
#[must_use]
pub fn card_value() -> Style {
    let p = active_palette();
    Style::default()
        .fg(p.fg_bright)
        .bg(p.surface)
        .add_modifier(Modifier::BOLD)
}

/// Card secondary value (tokens).
#[must_use]
pub fn card_secondary() -> Style {
    let p = active_palette();
    Style::default().fg(p.dim).bg(p.surface)
}

/// Status bar background.
#[must_use]
pub fn status_bar() -> Style {
    let p = active_palette();
    Style::default().fg(p.dim).bg(p.surface)
}

/// Status bar keybinding highlight.
#[must_use]
pub fn status_key() -> Style {
    let p = active_palette();
    Style::default()
        .fg(p.accent)
        .bg(p.surface)
        .add_modifier(Modifier::BOLD)
}

/// Total row (bold).
#[allow(dead_code)]
#[must_use]
pub fn total_row() -> Style {
    let p = active_palette();
    Style::default()
        .fg(p.fg_bright)
        .bg(p.bg)
        .add_modifier(Modifier::BOLD)
}

/// Highlighted cell style for updated token/cost values.
///
/// `intensity` ranges from 1.0 (just updated) to 0.0 (fully faded).
/// At full intensity: accent highlight text + bold.
/// As it fades: text colour interpolates back to `normal_fg`.
#[must_use]
pub fn highlight_cell(intensity: f64, normal_fg: Color) -> Style {
    let p = active_palette();
    if intensity <= 0.0 {
        return Style::default().fg(normal_fg).bg(p.bg);
    }

    let fg = lerp_color(normal_fg, p.highlight_green, intensity);
    let mut style = Style::default().fg(fg).bg(p.bg);
    // Bold for the first ~60% of the animation
    if intensity > 0.4 {
        style = style.add_modifier(Modifier::BOLD);
    }
    style
}

/// Format a percentage delta string and its semantic color based on the rounded display integer.
///
/// Basing color on the rounded display integer ensures `+1%` / `-1%` (at `±0.5%`)
/// are never colored `DIM` and `+25%` (e.g. at `24.6%`) is consistently colored `RED`.
#[must_use]
pub fn format_pct_delta(pct: f64) -> (String, Color) {
    if !pct.is_finite() {
        return ("—".to_string(), dim());
    }
    #[allow(clippy::cast_possible_truncation)]
    let rounded = pct.clamp(-100.0, 1000.0).round() as i64;
    let text = if rounded == 0 {
        "0%".to_string()
    } else if rounded >= 1000 {
        "+999%+".to_string()
    } else {
        format!("{rounded:+}%")
    };
    let color = if rounded < 0 {
        green()
    } else if rounded >= 25 {
        red()
    } else if rounded > 0 {
        yellow()
    } else {
        dim()
    };
    (text, color)
}

/// Stable colour for a model's API provider in usage visualizations.
#[must_use]
pub fn provider_color(provider: &str) -> Color {
    let theme = current_theme();
    let p = palette_for(theme);
    match theme {
        TuiTheme::Dark => match provider {
            "Anthropic" => Color::Rgb(255, 140, 80),
            "OpenAI" | "AWS Bedrock" | "Azure" => p.green,
            "Google" | "Vertex AI" => Color::Rgb(85, 150, 255),
            "DeepSeek" => Color::Rgb(180, 120, 255),
            "Mistral" => p.yellow,
            "Meta" => p.cyan,
            "Alibaba" => p.red,
            _ => p.dim,
        },
        TuiTheme::Light => match provider {
            "Anthropic" => Color::Rgb(198, 86, 22),
            "OpenAI" | "AWS Bedrock" | "Azure" => p.green,
            "Google" | "Vertex AI" => Color::Rgb(32, 92, 205),
            "DeepSeek" => Color::Rgb(118, 56, 196),
            "Mistral" => p.yellow,
            "Meta" => p.cyan,
            "Alibaba" => p.red,
            _ => p.dim,
        },
        TuiTheme::Colorblind => match provider {
            "Anthropic" => Color::Rgb(230, 159, 0),
            "OpenAI" | "AWS Bedrock" | "Azure" => Color::Rgb(0, 158, 115),
            "Google" | "Vertex AI" => Color::Rgb(86, 180, 233),
            "DeepSeek" => Color::Rgb(204, 121, 167),
            "Mistral" => Color::Rgb(240, 228, 66),
            "Meta" => Color::Rgb(0, 114, 178),
            "Alibaba" => Color::Rgb(213, 94, 0),
            _ => p.dim,
        },
    }
}

/// Linearly interpolate between two RGB colours.
#[must_use]
pub(crate) fn lerp_color(from: Color, to: Color, t: f64) -> Color {
    let t = t.clamp(0.0, 1.0);
    match (from, to) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let r = (f64::from(r1) + (f64::from(r2) - f64::from(r1)) * t) as u8;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let g = (f64::from(g1) + (f64::from(g2) - f64::from(g1)) * t) as u8;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let b = (f64::from(b1) + (f64::from(b2) - f64::from(b1)) * t) as u8;
            Color::Rgb(r, g, b)
        }
        // If not both RGB, just return target at high intensity, source otherwise
        _ => {
            if t > 0.5 {
                to
            } else {
                from
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::CostScale;

    #[test]
    fn cost_color_for_maps_zero_to_dim_and_positive_to_rgb() {
        let _guard = TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_theme(TuiTheme::Dark);
        assert_eq!(cost_color_for(0.0, CostScale::Item), dim());
        assert!(matches!(
            cost_color_for(35.0, CostScale::Daily { budget: None }),
            Color::Rgb(_, _, _)
        ));
        assert_ne!(
            cost_color_for(35.0, CostScale::Daily { budget: None }),
            cost_color_for(35.0, CostScale::Monthly { budget: None })
        );
    }

    #[test]
    fn set_theme_updates_palette_and_composite_styles() {
        let _guard = TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_theme(TuiTheme::Dark);
        assert_eq!(current_theme(), TuiTheme::Dark);
        let dark_bg = bg();
        let dark_text = text();

        set_theme(TuiTheme::Light);
        assert_eq!(current_theme(), TuiTheme::Light);
        assert_ne!(bg(), dark_bg);
        assert_ne!(text(), dark_text);
        assert_ne!(
            cost_color_for(35.0, CostScale::Daily { budget: None }),
            dim()
        );

        set_theme(TuiTheme::Colorblind);
        assert_eq!(current_theme(), TuiTheme::Colorblind);
        assert_eq!(bg(), dark_bg);
        assert_ne!(provider_color("Anthropic"), provider_color("OpenAI"));
        assert_ne!(provider_color("OpenAI"), provider_color("Alibaba"));

        set_theme(TuiTheme::Dark);
    }

    fn relative_luminance(color: Color) -> f64 {
        let Color::Rgb(r, g, b) = color else {
            panic!("expected RGB color, got {color:?}");
        };
        let to_linear = |channel: u8| {
            let s = f64::from(channel) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * to_linear(r) + 0.7152 * to_linear(g) + 0.0722 * to_linear(b)
    }

    fn contrast_ratio(a: Color, b: Color) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn all_themes_meet_wcag_contrast_for_selection_and_sparklines() {
        let _guard = TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for theme in [TuiTheme::Dark, TuiTheme::Light, TuiTheme::Colorblind] {
            set_theme(theme);
            let sel_ratio = contrast_ratio(selection_fg(), accent_dim());
            assert!(
                sel_ratio >= 4.5,
                "{theme:?}: selection_fg on accent_dim contrast {sel_ratio:.2} < 4.5"
            );
            let edit_ratio = contrast_ratio(selection_edit_fg(), accent_dim());
            assert!(
                edit_ratio >= 4.5,
                "{theme:?}: selection_edit_fg on accent_dim contrast {edit_ratio:.2} < 4.5"
            );
            let spark_ratio = contrast_ratio(accent_dim(), surface());
            assert!(
                spark_ratio >= 3.0,
                "{theme:?}: accent_dim on surface contrast {spark_ratio:.2} < 3.0"
            );
        }
        set_theme(TuiTheme::Dark);
    }

    #[test]
    fn format_pct_delta_bases_color_on_rounded_display_integer() {
        let _guard = TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_theme(TuiTheme::Dark);
        assert_eq!(format_pct_delta(0.5), ("+1%".to_string(), yellow()));
        assert_eq!(format_pct_delta(-0.5), ("-1%".to_string(), green()));
        assert_eq!(format_pct_delta(0.4), ("0%".to_string(), dim()));
        assert_eq!(format_pct_delta(-0.4), ("0%".to_string(), dim()));
        assert_eq!(format_pct_delta(24.4), ("+24%".to_string(), yellow()));
        assert_eq!(format_pct_delta(24.6), ("+25%".to_string(), red()));
        assert_eq!(format_pct_delta(1500.0), ("+999%+".to_string(), red()));
        assert_eq!(format_pct_delta(f64::NAN), ("—".to_string(), dim()));
    }

    #[test]
    fn colorblind_palette_assigns_distinct_semantic_colors() {
        let _guard = TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_theme(TuiTheme::Colorblind);
        let semantic = [
            accent(),
            accent_dim(),
            green(),
            yellow(),
            red(),
            cyan(),
            purple(),
            highlight_green(),
        ];
        for (i, a) in semantic.iter().enumerate() {
            for b in &semantic[i + 1..] {
                assert_ne!(a, b, "colorblind semantic collision: {a:?}");
            }
        }
        assert_ne!(accent(), cyan());
        assert_ne!(accent(), highlight_green());
        assert_ne!(cyan(), highlight_green());
        set_theme(TuiTheme::Dark);
    }

    #[test]
    fn header_uses_bright_fg_cyan_reserved_for_filters_and_scrim_dims_cells() {
        let _guard = TEST_THEME_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_theme(TuiTheme::Dark);
        assert_eq!(header().fg, Some(fg_bright()));
        assert_eq!(surface_header().fg, Some(fg_bright()));
        assert_eq!(surface_header().bg, Some(surface()));
        assert_eq!(filter_badge().fg, Some(cyan()));
        assert_eq!(filter_chip().fg, Some(cyan()));

        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(10, 3)).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                f.render_widget(
                    ratatui::widgets::Paragraph::new("Hello").style(header()),
                    area,
                );
                render_modal_scrim(f, area);
            })
            .unwrap();
        let cell = &terminal.backend().buffer()[(0, 0)];
        assert!(cell.modifier.contains(Modifier::DIM));
        assert_ne!(cell.fg, fg_bright());
    }
}
