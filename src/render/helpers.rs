use super::cost_color::{cost_rgb, CostScale};

/// Format a USD cost value with scale-aware perceptual RGB color coding.
pub fn format_cost_styled_for(cost: f64, scale: CostScale, color: bool) -> String {
    let s = format_cost(cost);
    if !color {
        return s;
    }
    match cost_rgb(cost, scale) {
        Some((r, g, b)) => ansi_rgb(r, g, b, &s, true),
        None => dim(&s, true),
    }
}

/// Format a cost value with item-scale perceptual color coding.
#[allow(dead_code)]
pub fn format_cost_styled(cost: f64, color: bool) -> String {
    format_cost_styled_for(cost, CostScale::Item, color)
}

/// Format a token count with dim styling for zeros.
pub fn format_tokens_styled(n: u64, color: bool) -> String {
    let s = format_tokens(n);
    if color && n == 0 {
        dim(&s, true)
    } else {
        s
    }
}

/// Format a USD cost value for display in the active display currency.
///
/// Rounds to 4 decimal places first (avoids float jitter in live TUI),
/// then selects precision based on magnitude and currency decimals:
/// - `$0.00` for zero
/// - `$0.0012` (4dp) for values under 1 minor unit
/// - `$123` (0dp) for values >= 100
/// - `$1.23` (2dp) for everything else
#[must_use]
pub fn format_cost(cost: f64) -> String {
    crate::currency::format_cost_active(cost)
}

#[must_use]
pub fn format_tokens_short(n: u64) -> String {
    if n >= 999_950_000 {
        format!("{:.1}B", n as f64 / 1e9)
    } else if n >= 999_950 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

/// Compute prompt cache hit percentage:
/// `cache_read / (input + cache_read + cache_write) * 100.0`.
/// Returns `None` when total prompt tokens are zero.
#[must_use]
pub fn cache_hit_pct(input: u64, cache_read: u64, cache_write: u64) -> Option<f64> {
    let prompt_total = input.saturating_add(cache_read).saturating_add(cache_write);
    if prompt_total == 0 {
        None
    } else {
        Some((cache_read as f64 / prompt_total as f64) * 100.0)
    }
}

/// Format prompt cache hit percentage for display (e.g. `"91.2%"`, or `"--"`).
#[must_use]
pub fn format_cache_hit(input: u64, cache_read: u64, cache_write: u64) -> String {
    match cache_hit_pct(input, cache_read, cache_write) {
        Some(pct) => format!("{pct:.1}%"),
        None => "--".to_string(),
    }
}

/// Format prompt cache hit percentage with ANSI color coding for CLI tables.
#[must_use]
pub fn format_cache_hit_styled(
    input: u64,
    cache_read: u64,
    cache_write: u64,
    color: bool,
) -> String {
    let s = format_cache_hit(input, cache_read, cache_write);
    if !color {
        return s;
    }
    match cache_hit_pct(input, cache_read, cache_write) {
        Some(pct) if pct >= 70.0 => green(&s, true),
        Some(pct) if pct >= 30.0 => yellow(&s, true),
        None | Some(_) => dim(&s, true),
    }
}

pub fn format_tokens(n: u64) -> String {
    if n == 0 {
        return "0".to_string();
    }
    let s = n.to_string();
    let mut result = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            result.push(',');
        }
        result.push(c);
    }
    result.chars().rev().collect()
}

// ---------------------------------------------------------------------------
// Color helpers
// ---------------------------------------------------------------------------

use std::io::IsTerminal;

/// Whether to emit ANSI color codes. Respects `NO_COLOR`, `CLICOLOR_FORCE`, and TTY status.
#[must_use]
pub fn use_color() -> bool {
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    if let Some(force) = std::env::var_os("CLICOLOR_FORCE") {
        if !force.is_empty() && force != "0" {
            return true;
        }
    }
    std::io::stdout().is_terminal()
}

fn ansi(code: &str, s: &str, color: bool) -> String {
    if color {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

/// Wrap `s` in a 24-bit foreground ANSI sequence when `color` is enabled.
#[must_use]
pub fn ansi_rgb(r: u8, g: u8, b: u8, s: &str, color: bool) -> String {
    if color {
        format!("\x1b[38;2;{r};{g};{b}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

pub fn bold(s: &str, color: bool) -> String {
    ansi("1", s, color)
}
pub fn dim(s: &str, color: bool) -> String {
    ansi("2", s, color)
}
pub fn cyan_bold(s: &str, color: bool) -> String {
    ansi("1;36", s, color)
}
pub fn green(s: &str, color: bool) -> String {
    ansi("32", s, color)
}
pub fn yellow(s: &str, color: bool) -> String {
    ansi("33", s, color)
}
#[allow(dead_code)]
pub fn red(s: &str, color: bool) -> String {
    ansi("31", s, color)
}

/// Apply bold to every element in a row.
pub fn bold_row(row: &mut [String], color: bool) {
    if !color {
        return;
    }
    for cell in row.iter_mut() {
        if !cell.is_empty() {
            *cell = bold(cell, true);
        }
    }
}

/// Style each element of the header row.
pub fn style_header(header: &mut [String], color: bool) {
    if !color {
        return;
    }
    for cell in header.iter_mut() {
        *cell = cyan_bold(cell, true);
    }
}

// ---------------------------------------------------------------------------
// Responsive columns
// ---------------------------------------------------------------------------

/// Terminal width in visible columns.
#[must_use]
pub fn terminal_width() -> usize {
    crossterm::terminal::size().map_or(120, |(w, _)| w as usize)
}

/// Visible width of a string, ignoring ANSI escape codes.
#[must_use]
pub fn display_width(s: &str) -> usize {
    let mut w = 0;
    let mut in_escape = false;
    for c in s.chars() {
        if in_escape {
            if c.is_ascii_alphabetic() {
                in_escape = false;
            }
        } else if c == '\x1b' {
            in_escape = true;
        } else {
            w += 1;
        }
    }
    w
}

/// Left-pad `s` with spaces so its visible [`display_width`] is at least `target_width`.
/// Safe for multi-byte UTF-8 currency symbols (`€`, `£`, `¥`, `₹`) and ANSI sequences.
#[must_use]
pub fn pad_left_width(s: &str, target_width: usize) -> String {
    let w = display_width(s);
    if w >= target_width {
        s.to_string()
    } else {
        format!("{}{s}", " ".repeat(target_width - w))
    }
}

/// Right-pad `s` with spaces so its visible [`display_width`] is at least `target_width`.
/// Safe for multi-byte UTF-8 currency symbols (`€`, `£`, `¥`, `₹`) and ANSI sequences.
#[must_use]
pub fn pad_right_width(s: &str, target_width: usize) -> String {
    let w = display_width(s);
    if w >= target_width {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(target_width - w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_tokens() {
        assert_eq!(format_tokens(0), "0");
        assert_eq!(format_tokens(123), "123");
        assert_eq!(format_tokens(1234), "1,234");
        assert_eq!(format_tokens(1234567), "1,234,567");
    }

    #[test]
    fn test_format_tokens_short_rounding_boundaries() {
        assert_eq!(format_tokens_short(999), "999");
        assert_eq!(format_tokens_short(1_000), "1.0K");
        assert_eq!(format_tokens_short(999_949), "999.9K");
        assert_eq!(format_tokens_short(999_950), "1.0M");
        assert_eq!(format_tokens_short(999_950_000), "1.0B");
    }

    #[test]
    fn test_format_cost() {
        assert_eq!(format_cost(0.0), "$0.00");
        assert_eq!(format_cost(1.50), "$1.50");
        assert_eq!(format_cost(0.005), "$0.0050");
    }

    #[test]
    fn test_use_color_does_not_panic() {
        // Just ensure it runs without panicking in test context
        let _ = use_color();
    }

    #[test]
    fn test_format_cost_styled_no_color() {
        // Without color, should return plain string
        assert_eq!(format_cost_styled(0.0, false), "$0.00");
        assert_eq!(format_cost_styled(1.50, false), "$1.50");
        assert_eq!(
            format_cost_styled_for(35.0, CostScale::Daily { budget: None }, false),
            "$35.00"
        );
    }

    #[test]
    fn test_format_cost_styled_for_ansi_rgb_and_dim() {
        let zero = format_cost_styled_for(0.0, CostScale::Daily { budget: None }, true);
        assert_eq!(zero, "\x1b[2m$0.00\x1b[0m");

        let daily_mid = format_cost_styled_for(35.0, CostScale::Daily { budget: None }, true);
        assert!(daily_mid.starts_with("\x1b[38;2;"));
        assert!(daily_mid.ends_with("$35.00\x1b[0m"));
        assert_eq!(display_width(&daily_mid), "$35.00".len());

        let monthly_same = format_cost_styled_for(35.0, CostScale::Monthly { budget: None }, true);
        assert_ne!(daily_mid, monthly_same);
    }

    #[test]
    fn test_format_tokens_styled_no_color() {
        assert_eq!(format_tokens_styled(0, false), "0");
        assert_eq!(format_tokens_styled(1234, false), "1,234");
    }

    #[test]
    fn test_format_cache_hit() {
        assert_eq!(cache_hit_pct(0, 0, 0), None);
        assert_eq!(format_cache_hit(0, 0, 0), "--");
        assert_eq!(format_cache_hit(100, 900, 0), "90.0%");
        assert_eq!(format_cache_hit(100, 300, 100), "60.0%");
        assert_eq!(format_cache_hit_styled(100, 900, 0, false), "90.0%");
    }

    #[test]
    fn multibyte_currency_display_width_and_padding_never_slice_bytes() {
        use crate::currency::{CurrencySpec, TestCurrencyGuard};

        let _guard = TestCurrencyGuard::set(CurrencySpec {
            code: "EUR".into(),
            symbol: "€".into(),
            decimals: 2,
            rate_per_usd: 0.9,
        });
        let formatted = format_cost(10.0);
        assert_eq!(formatted, "€9.00");
        assert_eq!(formatted.len(), 7); // '€' is 3 UTF-8 bytes
        assert_eq!(display_width(&formatted), 5);
        assert_eq!(pad_left_width(&formatted, 8), "   €9.00");
        assert_eq!(pad_right_width(&formatted, 8), "€9.00   ");

        let styled = format_cost_styled_for(10.0, CostScale::Daily { budget: None }, true);
        assert_eq!(display_width(&styled), 5);

        let _jpy = TestCurrencyGuard::set(CurrencySpec {
            code: "INR".into(),
            symbol: "₹".into(),
            decimals: 2,
            rate_per_usd: 84.0,
        });
        assert_eq!(format_cost(1.0), "₹84.00");
        assert_eq!(display_width(&format_cost(1.0)), 6);
    }
}
