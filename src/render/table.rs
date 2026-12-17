use tabled::builder::Builder;
use tabled::settings::object::Columns;
use tabled::settings::{Alignment, Modify, Style};
use tabled::{Table, Tabled};

use crate::display;
use crate::types::{Report, SessionReport};

use super::cost_color::CostScale;
use super::helpers::{
    bold_row, dim, display_width, format_cache_hit, format_cache_hit_styled, format_cost,
    format_cost_styled_for, format_tokens, format_tokens_short, format_tokens_styled,
    pad_left_width, pad_right_width, style_header, terminal_width, use_color,
};

#[derive(Tabled)]
struct DiscoverRow {
    #[tabled(rename = "Provider")]
    provider: String,
    #[tabled(rename = "Status")]
    status: String,
    #[tabled(rename = "Data Dir")]
    data_dir: String,
    #[tabled(rename = "Files")]
    files: String,
}

pub fn print_table(report: &Report, breakdown: bool, col_cfg: &crate::config::ColumnConfig) {
    if report.summaries.is_empty() {
        println!("No usage data found.");
        return;
    }

    if breakdown {
        print_breakdown_table(report, col_cfg);
    } else {
        print_compact_table(report, col_cfg);
    }

    if let Some(ref note) = report.truncation_note {
        println!("Note: {note}");
    }
    if let Some(note) = format_unpriced_footer(report) {
        println!("{note}");
    }
}

#[must_use]
pub(crate) fn format_unpriced_footer(report: &Report) -> Option<String> {
    if report.unpriced_models.is_empty() {
        return None;
    }
    let models_str = if report.unpriced_models.len() <= 5 {
        report.unpriced_models.join(", ")
    } else {
        let head = report.unpriced_models[..5].join(", ");
        format!("{head}, and {} more", report.unpriced_models.len() - 5)
    };
    Some(format!(
        "Note: {} unpriced request(s) for model(s): {models_str}. Configure pricing_override.json for custom models.",
        report.unpriced_requests
    ))
}

fn format_cost_or_unpriced_styled(
    cost: f64,
    unpriced_requests: u64,
    scale: CostScale,
    color: bool,
) -> String {
    if unpriced_requests > 0 && cost == 0.0 {
        dim("—", color)
    } else {
        format_cost_styled_for(cost, scale, color)
    }
}

#[derive(Clone, Copy)]
#[allow(clippy::similar_names)]
struct BreakdownCols {
    show_in: bool,
    show_out: bool,
    show_cw: bool,
    show_cr: bool,
    show_cache_hit: bool,
    show_client: bool,
    show_api: bool,
    show_total: bool,
    show_cost: bool,
}

impl BreakdownCols {
    /// Mask responsive column choices against user config toggles.
    /// A column is only shown if both the responsive set AND config allow it.
    fn mask(self, cfg: &crate::config::ColumnConfig) -> Self {
        Self {
            show_in: self.show_in && cfg.input,
            show_out: self.show_out && cfg.output,
            show_cw: self.show_cw && cfg.cache_write,
            show_cr: self.show_cr && cfg.cache_read,
            show_cache_hit: self.show_cache_hit && cfg.cache_hit,
            show_client: self.show_client && cfg.client,
            show_api: self.show_api && cfg.api_provider,
            show_total: self.show_total && cfg.total_tokens,
            show_cost: self.show_cost && cfg.cost,
        }
    }

    /// Input and Output values as displayed.
    ///
    /// CLI report tables do not render a Thinking column, so thinking tokens
    /// always fold into Output. Hidden cache reads and cache writes fold into
    /// Input unless their own columns are visible. Cache % still uses raw input.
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
        if !self.show_cr {
            shown_input = shown_input.saturating_add(cache_read);
        }
        if !self.show_cw {
            shown_input = shown_input.saturating_add(cache_write);
        }
        let shown_output = output.saturating_add(thinking);
        (shown_input, shown_output)
    }
}

fn print_breakdown_table(report: &Report, col_cfg: &crate::config::ColumnConfig) {
    let color = use_color();
    let width = terminal_width();

    // Try column sets from most to fewest until the table fits.
    // Hide priority: client, api_provider, cache_write, cache_read, in+out
    let column_sets = [
        BreakdownCols {
            show_in: true,
            show_out: true,
            show_cw: true,
            show_cr: true,
            show_cache_hit: true,
            show_client: true,
            show_api: true,
            show_total: true,
            show_cost: true,
        },
        BreakdownCols {
            show_in: true,
            show_out: true,
            show_cw: true,
            show_cr: true,
            show_cache_hit: true,
            show_client: false,
            show_api: true,
            show_total: true,
            show_cost: true,
        },
        BreakdownCols {
            show_in: true,
            show_out: true,
            show_cw: true,
            show_cr: true,
            show_cache_hit: true,
            show_client: false,
            show_api: false,
            show_total: true,
            show_cost: true,
        },
        BreakdownCols {
            show_in: true,
            show_out: true,
            show_cw: false,
            show_cr: true,
            show_cache_hit: false,
            show_client: false,
            show_api: false,
            show_total: true,
            show_cost: true,
        },
        BreakdownCols {
            show_in: true,
            show_out: true,
            show_cw: false,
            show_cr: false,
            show_cache_hit: false,
            show_client: false,
            show_api: false,
            show_total: true,
            show_cost: true,
        },
        BreakdownCols {
            show_in: false,
            show_out: false,
            show_cw: false,
            show_cr: false,
            show_cache_hit: false,
            show_client: false,
            show_api: false,
            show_total: true,
            show_cost: true,
        },
    ];

    for cols in &column_sets {
        let masked = cols.mask(col_cfg);
        let table = render_breakdown(report, color, masked);
        let first_line = table.lines().next().unwrap_or("");
        if display_width(first_line) <= width || (!masked.show_in && !masked.show_out) {
            println!("{table}");
            return;
        }
    }
}

#[allow(clippy::too_many_lines)]
fn render_breakdown(report: &Report, color: bool, cols: BreakdownCols) -> String {
    let cost_scale = CostScale::from_period(&report.period);
    let BreakdownCols {
        show_in,
        show_out,
        show_cw,
        show_cr,
        show_cache_hit,
        show_client,
        show_api,
        show_total,
        show_cost,
    } = cols;
    let mut header: Vec<String> = vec!["Date".into(), "Model".into()];
    if show_api {
        header.push("API Provider".into());
    }
    if show_client {
        header.push("Client".into());
    }
    if show_in {
        header.push("Input".into());
    }
    if show_out {
        header.push("Output".into());
    }
    if show_cw {
        header.push("Cache Write".into());
    }
    if show_cr {
        header.push("Cache Read".into());
    }
    if show_cache_hit {
        header.push("Cache %".into());
    }
    if show_total {
        header.push("Total Tokens".into());
    }
    if show_cost {
        header.push("Cost".into());
    }
    style_header(&mut header, color);

    let first_numeric_col = 2 + usize::from(show_api) + usize::from(show_client);

    let mut builder = Builder::default();
    builder.push_record(header);

    for summary in &report.summaries {
        let mut row: Vec<String> = vec![summary.label.clone(), String::new()];
        if show_api {
            row.push(String::new());
        }
        if show_client {
            row.push(String::new());
        }
        cols.push_summary_metric_cols(&mut row, summary, cost_scale, color);
        bold_row(&mut row, color);
        builder.push_record(row);

        // Build disambiguation suffixes for model names when columns are hidden
        let shortened: Vec<String> = summary
            .models
            .iter()
            .map(|m| display::display_model(&m.model))
            .collect();

        // Detect duplicates that need disambiguation
        let needs_suffix: Vec<Option<String>> = if show_api && show_client {
            // Both columns visible — no suffix needed
            vec![None; shortened.len()]
        } else {
            build_disambiguation_suffixes(&summary.models, &shortened, show_api, show_client)
        };

        for (i, model) in summary.models.iter().enumerate() {
            let model_total = model.total_tokens();

            let label = match &needs_suffix[i] {
                Some(suffix) => format!("  {} ({})", shortened[i], suffix),
                None => format!("  {}", shortened[i]),
            };
            let mut row: Vec<String> = vec![String::new(), label];
            if show_api {
                row.push(display::infer_api_provider(model.effective_raw_model()).to_string());
            }
            if show_client {
                row.push(display::display_client(&model.provider).into_owned());
            }
            let (shown_in, shown_out) = cols.folded_in_out(
                model.input_tokens,
                model.output_tokens,
                model.cache_read_tokens,
                model.cache_creation_tokens,
                model.thinking_tokens,
            );
            if show_in {
                row.push(format_tokens_styled(shown_in, color));
            }
            if show_out {
                row.push(format_tokens_styled(shown_out, color));
            }
            if show_cw {
                row.push(format_tokens_styled(model.cache_creation_tokens, color));
            }
            if show_cr {
                row.push(format_tokens_styled(model.cache_read_tokens, color));
            }
            if show_cache_hit {
                row.push(format_cache_hit_styled(
                    model.input_tokens,
                    model.cache_read_tokens,
                    model.cache_creation_tokens,
                    color,
                ));
            }
            if show_total {
                row.push(format_tokens_styled(model_total, color));
            }
            if show_cost {
                row.push(format_cost_or_unpriced_styled(
                    model.cost_usd,
                    model.unpriced_requests,
                    cost_scale,
                    color,
                ));
            }
            builder.push_record(row);
        }
    }

    let mut row: Vec<String> = vec!["TOTAL".into(), String::new()];
    if show_api {
        row.push(String::new());
    }
    if show_client {
        row.push(String::new());
    }
    cols.push_grand_total_cols(&mut row, report);
    bold_row(&mut row, color);
    builder.push_record(row);

    builder
        .build()
        .with(Style::rounded())
        .with(Modify::new(Columns::new(first_numeric_col..)).with(Alignment::right()))
        .to_string()
}

/// Build disambiguation suffixes for model sub-rows when Client/API Provider
/// columns are hidden and duplicate shortened model names exist.
fn build_disambiguation_suffixes(
    models: &[crate::types::ModelUsage],
    shortened: &[String],
    show_api: bool,
    show_client: bool,
) -> Vec<Option<String>> {
    use std::collections::HashMap;

    // Count occurrences of each shortened name
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for s in shortened {
        *counts.entry(s.as_str()).or_default() += 1;
    }

    shortened
        .iter()
        .enumerate()
        .map(|(i, s)| {
            if counts[s.as_str()] <= 1 {
                return None; // No duplicate, no suffix needed
            }

            let mut parts: Vec<String> = Vec::new();
            if !show_api {
                let api = display::infer_api_provider(models[i].effective_raw_model());
                if !api.is_empty() {
                    parts.push(api.to_string());
                }
            }
            if !show_client {
                parts.push(display::display_client(&models[i].provider).into_owned());
            }

            if parts.is_empty() {
                None
            } else {
                Some(parts.join(", "))
            }
        })
        .collect()
}

fn print_compact_table(report: &Report, col_cfg: &crate::config::ColumnConfig) {
    let color = use_color();
    let width = terminal_width();

    let column_sets = [
        BreakdownCols {
            show_in: true,
            show_out: true,
            show_cw: true,
            show_cr: true,
            show_cache_hit: true,
            show_client: false,
            show_api: false,
            show_total: true,
            show_cost: true,
        },
        BreakdownCols {
            show_in: true,
            show_out: true,
            show_cw: false,
            show_cr: true,
            show_cache_hit: false,
            show_client: false,
            show_api: false,
            show_total: true,
            show_cost: true,
        },
        BreakdownCols {
            show_in: true,
            show_out: true,
            show_cw: false,
            show_cr: false,
            show_cache_hit: false,
            show_client: false,
            show_api: false,
            show_total: true,
            show_cost: true,
        },
        BreakdownCols {
            show_in: false,
            show_out: false,
            show_cw: false,
            show_cr: false,
            show_cache_hit: false,
            show_client: false,
            show_api: false,
            show_total: true,
            show_cost: true,
        },
    ];

    for cols in &column_sets {
        let masked = cols.mask(col_cfg);
        let table = render_compact(report, color, masked);
        let first_line = table.lines().next().unwrap_or("");
        if display_width(first_line) <= width || (!masked.show_in && !masked.show_out) {
            println!("{table}");
            return;
        }
    }
}

#[allow(clippy::similar_names, clippy::too_many_lines)]
fn render_compact(report: &Report, color: bool, cols: BreakdownCols) -> String {
    let cost_scale = CostScale::from_period(&report.period);
    let BreakdownCols {
        show_in,
        show_out,
        show_cw,
        show_cr,
        show_cache_hit,
        show_total,
        show_cost,
        ..
    } = cols;
    let mut header: Vec<String> = vec!["Date".into()];
    if show_in {
        header.push("Input".into());
    }
    if show_out {
        header.push("Output".into());
    }
    if show_cw {
        header.push("Cache Write".into());
    }
    if show_cr {
        header.push("Cache Read".into());
    }
    if show_cache_hit {
        header.push("Cache %".into());
    }
    if show_total {
        header.push("Total Tokens".into());
    }
    if show_cost {
        header.push("Cost".into());
    }
    style_header(&mut header, color);

    let first_numeric_col = 1;

    let mut builder = Builder::default();
    builder.push_record(header);

    for summary in &report.summaries {
        let mut row: Vec<String> = vec![summary.label.clone()];
        cols.push_summary_metric_cols(&mut row, summary, cost_scale, color);
        builder.push_record(row);
    }

    let mut row: Vec<String> = vec!["TOTAL".into()];
    cols.push_grand_total_cols(&mut row, report);
    bold_row(&mut row, color);
    builder.push_record(row);

    builder
        .build()
        .with(Style::rounded())
        .with(Modify::new(Columns::new(first_numeric_col..)).with(Alignment::right()))
        .to_string()
}

impl BreakdownCols {
    fn push_summary_metric_cols(
        self,
        row: &mut Vec<String>,
        summary: &crate::types::PeriodSummary,
        cost_scale: CostScale,
        color: bool,
    ) {
        let cache_write = summary.total_cache_creation();
        let cache_read = summary.total_cache_read();
        let total = summary
            .total_input
            .saturating_add(summary.total_output)
            .saturating_add(cache_write)
            .saturating_add(cache_read)
            .saturating_add(summary.total_thinking);
        let (shown_in, shown_out) = self.folded_in_out(
            summary.total_input,
            summary.total_output,
            cache_read,
            cache_write,
            summary.total_thinking,
        );
        if self.show_in {
            row.push(format_tokens_styled(shown_in, color));
        }
        if self.show_out {
            row.push(format_tokens_styled(shown_out, color));
        }
        if self.show_cw {
            row.push(format_tokens_styled(cache_write, color));
        }
        if self.show_cr {
            row.push(format_tokens_styled(cache_read, color));
        }
        if self.show_cache_hit {
            row.push(format_cache_hit_styled(
                summary.total_input,
                cache_read,
                cache_write,
                color,
            ));
        }
        if self.show_total {
            row.push(format_tokens_styled(total, color));
        }
        if self.show_cost {
            row.push(format_cost_or_unpriced_styled(
                summary.total_cost,
                summary.unpriced_requests,
                cost_scale,
                color,
            ));
        }
    }

    fn push_grand_total_cols(self, row: &mut Vec<String>, report: &Report) {
        let totals = grand_totals(report);
        let (shown_in, shown_out) = self.folded_in_out(
            totals.input,
            totals.output,
            totals.cache_read,
            totals.cache_write,
            totals.thinking,
        );
        if self.show_in {
            row.push(format_tokens(shown_in));
        }
        if self.show_out {
            row.push(format_tokens(shown_out));
        }
        if self.show_cw {
            row.push(format_tokens(totals.cache_write));
        }
        if self.show_cr {
            row.push(format_tokens(totals.cache_read));
        }
        if self.show_cache_hit {
            row.push(format_cache_hit(
                totals.input,
                totals.cache_read,
                totals.cache_write,
            ));
        }
        if self.show_total {
            row.push(format_tokens(totals.total));
        }
        if self.show_cost {
            if report.unpriced_requests > 0 && report.total_cost == 0.0 {
                row.push("—".to_string());
            } else {
                row.push(format_cost(report.total_cost));
            }
        }
    }
}

struct GrandTotals {
    input: u64,
    output: u64,
    cache_write: u64,
    cache_read: u64,
    thinking: u64,
    total: u64,
}

fn grand_totals(report: &Report) -> GrandTotals {
    let input: u64 = report.summaries.iter().map(|s| s.total_input).sum();
    let output: u64 = report.summaries.iter().map(|s| s.total_output).sum();
    let cache_write: u64 = report
        .summaries
        .iter()
        .map(crate::types::PeriodSummary::total_cache_creation)
        .sum();
    let cache_read: u64 = report
        .summaries
        .iter()
        .map(crate::types::PeriodSummary::total_cache_read)
        .sum();
    let thinking: u64 = report.summaries.iter().map(|s| s.total_thinking).sum();
    let total = input
        .saturating_add(output)
        .saturating_add(cache_write)
        .saturating_add(cache_read)
        .saturating_add(thinking);
    GrandTotals {
        input,
        output,
        cache_write,
        cache_read,
        thinking,
        total,
    }
}

pub fn print_markdown(report: &Report, breakdown: bool, col_cfg: &crate::config::ColumnConfig) {
    println!("{}", render_markdown(report, breakdown, col_cfg));
}

fn md_cell(s: &str) -> String {
    s.replace("\r\n", " ")
        .replace(['\r', '\n'], " ")
        .replace('|', "\\|")
}

fn md_row(cells: &[String]) -> String {
    let escaped: Vec<String> = cells.iter().map(|c| md_cell(c)).collect();
    format!("| {} |", escaped.join(" | "))
}

fn md_header_and_separator(cols: BreakdownCols, breakdown: bool) -> (String, String) {
    let text_cols = 1 + usize::from(breakdown)
        * (1 + usize::from(cols.show_api) + usize::from(cols.show_client));
    let mut header: Vec<String> = vec!["Date".into()];
    if breakdown {
        header.push("Model".into());
        if cols.show_api {
            header.push("API Provider".into());
        }
        if cols.show_client {
            header.push("Client".into());
        }
    }
    if cols.show_in {
        header.push("Input".into());
    }
    if cols.show_out {
        header.push("Output".into());
    }
    if cols.show_cw {
        header.push("Cache Write".into());
    }
    if cols.show_cr {
        header.push("Cache Read".into());
    }
    if cols.show_cache_hit {
        header.push("Cache %".into());
    }
    if cols.show_total {
        header.push("Total Tokens".into());
    }
    if cols.show_cost {
        header.push("Cost".into());
    }

    let sep: Vec<String> = (0..header.len())
        .map(|idx| {
            if idx < text_cols {
                ":---".to_string()
            } else {
                "---:".to_string()
            }
        })
        .collect();
    (md_row(&header), format!("| {} |", sep.join(" | ")))
}

fn md_model_row(
    model: &crate::types::ModelUsage,
    cols: BreakdownCols,
    cost_scale: CostScale,
) -> String {
    let mut mrow: Vec<String> = vec![String::new(), display::display_model(&model.model)];
    if cols.show_api {
        mrow.push(display::infer_api_provider(model.effective_raw_model()).to_string());
    }
    if cols.show_client {
        mrow.push(display::display_client(&model.provider).into_owned());
    }
    let (shown_in, shown_out) = cols.folded_in_out(
        model.input_tokens,
        model.output_tokens,
        model.cache_read_tokens,
        model.cache_creation_tokens,
        model.thinking_tokens,
    );
    if cols.show_in {
        mrow.push(format_tokens(shown_in));
    }
    if cols.show_out {
        mrow.push(format_tokens(shown_out));
    }
    if cols.show_cw {
        mrow.push(format_tokens(model.cache_creation_tokens));
    }
    if cols.show_cr {
        mrow.push(format_tokens(model.cache_read_tokens));
    }
    if cols.show_cache_hit {
        mrow.push(format_cache_hit(
            model.input_tokens,
            model.cache_read_tokens,
            model.cache_creation_tokens,
        ));
    }
    if cols.show_total {
        mrow.push(format_tokens(model.total_tokens()));
    }
    if cols.show_cost {
        mrow.push(format_cost_or_unpriced_styled(
            model.cost_usd,
            model.unpriced_requests,
            cost_scale,
            false,
        ));
    }
    md_row(&mrow)
}

#[must_use]
pub fn render_markdown(
    report: &Report,
    breakdown: bool,
    col_cfg: &crate::config::ColumnConfig,
) -> String {
    if report.summaries.is_empty() {
        return "No usage data found.".to_string();
    }

    let cols = BreakdownCols {
        show_in: true,
        show_out: true,
        show_cw: true,
        show_cr: true,
        show_cache_hit: true,
        show_client: breakdown,
        show_api: breakdown,
        show_total: true,
        show_cost: true,
    }
    .mask(col_cfg);

    let (header_line, sep_line) = md_header_and_separator(cols, breakdown);
    let mut lines = vec![header_line, sep_line];

    let cost_scale = CostScale::from_period(&report.period);
    for summary in &report.summaries {
        let mut row: Vec<String> = vec![if breakdown {
            format!("**{}**", summary.label)
        } else {
            summary.label.clone()
        }];
        if breakdown {
            row.push(String::new());
            if cols.show_api {
                row.push(String::new());
            }
            if cols.show_client {
                row.push(String::new());
            }
        }
        cols.push_summary_metric_cols(&mut row, summary, cost_scale, false);
        lines.push(md_row(&row));

        if breakdown {
            for model in &summary.models {
                lines.push(md_model_row(model, cols, cost_scale));
            }
        }
    }

    let mut total_row: Vec<String> = vec!["**TOTAL**".into()];
    if breakdown {
        total_row.push(String::new());
        if cols.show_api {
            total_row.push(String::new());
        }
        if cols.show_client {
            total_row.push(String::new());
        }
    }
    cols.push_grand_total_cols(&mut total_row, report);
    lines.push(md_row(&total_row));

    if let Some(ref note) = report.truncation_note {
        lines.push(String::new());
        lines.push(format!("Note: {note}"));
    }
    if let Some(note) = format_unpriced_footer(report) {
        lines.push(String::new());
        lines.push(note);
    }

    lines.join("\n")
}

pub fn print_statusline(
    total_cost: f64,
    unpriced_requests: u64,
    total_tokens: u64,
    provider_count: usize,
    period_label: &str,
    cost_scale: CostScale,
    color: bool,
) {
    let provider_str = if provider_count == 1 {
        "1 provider".to_string()
    } else {
        format!("{provider_count} providers")
    };

    println!(
        "{} | {} | {} | {}",
        format_cost_or_unpriced_styled(total_cost, unpriced_requests, cost_scale, color),
        format_tokens_short(total_tokens),
        provider_str,
        period_label
    );
}

pub fn print_budget(status: &crate::pacemaker::BudgetStatus) {
    let rendered = render_budget(status);
    if rendered.is_empty() {
        println!("No budgets configured. Set [budget] in ~/.config/tokemon/config.toml");
    } else {
        println!("{rendered}");
    }
}

#[must_use]
pub(crate) fn render_budget(status: &crate::pacemaker::BudgetStatus) -> String {
    let lines = [
        ("Daily", status.daily),
        ("Weekly", status.weekly),
        ("Monthly", status.monthly),
    ];

    let active_rows: Vec<(&str, crate::pacemaker::BudgetPeriod, String, String)> = lines
        .iter()
        .filter_map(|(label, budget)| {
            budget.map(|bp| {
                (
                    *label,
                    bp,
                    crate::currency::format_fixed_active(bp.spent),
                    crate::currency::format_fixed_active(bp.limit),
                )
            })
        })
        .collect();

    if active_rows.is_empty() {
        return String::new();
    }

    let spent_col_w = active_rows
        .iter()
        .map(|(_, _, spent_s, _)| display_width(spent_s))
        .fold(9usize, usize::max);
    let limit_col_w = active_rows
        .iter()
        .map(|(_, _, _, limit_s)| display_width(limit_s))
        .fold(9usize, usize::max);

    let mut out = Vec::with_capacity(active_rows.len());
    for (label, bp, spent_s, limit_s) in active_rows {
        let (spent, limit) = (bp.spent, bp.limit);
        let pct = if limit > 0.0 {
            spent / limit * 100.0
        } else {
            0.0
        };
        let bar = progress_bar(pct, 10);
        let status_flag = if limit > 0.0 && spent >= limit {
            "OVER"
        } else if pct > 90.0 {
            "!!"
        } else if pct > 60.0 {
            "!"
        } else {
            "ok"
        };
        let proj = match bp.projected_spend {
            Some(p) => format!("proj {}", crate::currency::format_fixed_active(p)),
            None => "proj —".to_string(),
        };
        let cadence = if status.workdays_only && label != "Daily" {
            "  (workdays)"
        } else {
            ""
        };
        out.push(format!(
            "{:<8} {} / {} [{}] {:>5.1}%  {:<4}  [{}]  {}{}",
            format!("{label}:"),
            pad_left_width(&spent_s, spent_col_w),
            pad_right_width(&limit_s, limit_col_w),
            bar,
            pct,
            status_flag,
            bp.pace_status.label(),
            proj,
            cadence
        ));
    }

    out.join("\n")
}

fn progress_bar(pct: f64, width: usize) -> String {
    let filled = ((pct / 100.0) * width as f64).min(width as f64) as usize;
    let empty = width.saturating_sub(filled);
    format!("{}{}", "#".repeat(filled), "-".repeat(empty))
}

pub fn print_discover(providers: &[crate::types::ProviderInfo]) {
    let rows: Vec<DiscoverRow> = providers
        .iter()
        .map(|info| DiscoverRow {
            provider: format!("{} ({})", info.display_name, info.name),
            status: if info.available {
                "Found".to_string()
            } else {
                "None".to_string()
            },
            data_dir: info.data_dir.clone(),
            files: format_tokens(info.file_count as u64),
        })
        .collect();

    let table = Table::new(&rows).with(Style::rounded()).to_string();
    println!("{table}");
}

pub fn print_sessions_table(report: &SessionReport) {
    let color = use_color();

    let mut header: Vec<String> = vec![
        "Session".into(),
        "Date".into(),
        "Client".into(),
        "Model".into(),
        "Total Tokens".into(),
        "Cost".into(),
    ];
    style_header(&mut header, color);

    let mut builder = Builder::default();
    builder.push_record(header);

    for s in &report.sessions {
        let sid: String = s.session_id.chars().take(8).collect();
        let row: Vec<String> = vec![
            sid,
            s.date.format("%Y-%m-%d").to_string(),
            s.client.clone(),
            s.dominant_model.clone(),
            format_tokens_styled(s.total_tokens, color),
            format_cost_styled_for(s.cost, CostScale::Item, color),
        ];
        builder.push_record(row);
    }

    let count_label = format!("TOTAL ({})", report.sessions.len());
    let mut row: Vec<String> = vec![
        count_label,
        String::new(),
        String::new(),
        String::new(),
        format_tokens(report.total_tokens),
        format_cost(report.total_cost),
    ];
    bold_row(&mut row, color);
    builder.push_record(row);

    let table = builder
        .build()
        .with(Style::rounded())
        .with(Modify::new(Columns::new(4..)).with(Alignment::right()))
        .to_string();

    println!("{table}");
}

#[cfg(test)]
mod tests {
    use crate::display;

    #[test]
    fn test_display_model() {
        assert_eq!(
            display::display_model("claude-opus-4-1-20250805"),
            "opus-4-1"
        );
        assert_eq!(
            display::display_model("claude-sonnet-4-20250514"),
            "sonnet-4"
        );
        assert_eq!(
            display::display_model("claude-opus-4-5-20251101"),
            "opus-4-5"
        );
        assert_eq!(display::display_model("gpt-5-codex"), "gpt-5-codex");
        assert_eq!(
            display::display_model("gemini-2.5-flash"),
            "gemini-2.5-flash"
        );
        assert_eq!(
            display::display_model("vertexai.gemini-2.5-flash"),
            "gemini-2.5-flash"
        );
        assert_eq!(display::display_model("openai/gpt-4o"), "gpt-4o");
    }

    #[test]
    fn column_config_hides_total_tokens_and_cost_in_cli_tables() {
        use super::{render_breakdown, render_compact, BreakdownCols};
        use crate::config::ColumnConfig;
        use crate::types::{ModelUsage, PeriodSummary, Report};
        use chrono::{NaiveDate, Utc};

        let report = Report {
            period: "daily".to_string(),
            generated_at: Utc::now(),
            providers_found: vec!["codex".to_string()],
            summaries: vec![PeriodSummary {
                date: NaiveDate::from_ymd_opt(2026, 1, 1).expect("valid date"),
                label: "2026-01-01".to_string(),
                models: vec![ModelUsage {
                    model: "gpt-5".to_string(),
                    provider: "codex".to_string(),
                    input_tokens: 100,
                    output_tokens: 50,
                    cost_usd: 1.25,
                    request_count: 1,
                    ..Default::default()
                }],
                total_input: 100,
                total_output: 50,
                total_thinking: 0,
                total_cost: 1.25,
                total_requests: 1,
                unpriced_requests: 0,
                total_cache_creation_override: None,
                total_cache_read_override: None,
            }],
            total_cost: 1.25,
            total_tokens: 150,
            unpriced_requests: 0,
            unpriced_models: Vec::new(),
            priced_coverage_pct: None,
            truncation_note: None,
        };

        let cfg = ColumnConfig {
            total_tokens: false,
            cost: false,
            ..ColumnConfig::default()
        };
        let cols = BreakdownCols {
            show_in: true,
            show_out: true,
            show_cw: false,
            show_cr: false,
            show_cache_hit: false,
            show_client: false,
            show_api: false,
            show_total: true,
            show_cost: true,
        }
        .mask(&cfg);

        let compact = render_compact(&report, false, cols);
        assert!(compact.contains("Input"));
        assert!(!compact.contains("Total Tokens"));
        assert!(!compact.contains("Cost"));

        let breakdown = render_breakdown(&report, false, cols);
        assert!(breakdown.contains("Input"));
        assert!(!breakdown.contains("Total Tokens"));
        assert!(!breakdown.contains("Cost"));
    }

    #[test]
    fn cli_tables_fold_hidden_cache_and_thinking_and_preserve_cache_hit() {
        use super::{render_breakdown, render_compact, BreakdownCols};
        use crate::types::{ModelUsage, PeriodSummary, Report};
        use chrono::{NaiveDate, Utc};

        let report = Report {
            period: "daily".to_string(),
            generated_at: Utc::now(),
            providers_found: vec!["codex".to_string()],
            summaries: vec![PeriodSummary {
                date: NaiveDate::from_ymd_opt(2026, 1, 1).expect("valid date"),
                label: "2026-01-01".to_string(),
                models: vec![ModelUsage {
                    model: "gpt-5".to_string(),
                    provider: "codex".to_string(),
                    input_tokens: 100,
                    output_tokens: 20,
                    cache_read_tokens: 300,
                    cache_creation_tokens: 40,
                    thinking_tokens: 5,
                    cost_usd: 1.99,
                    request_count: 1,
                    ..Default::default()
                }],
                total_input: 100,
                total_output: 20,
                total_thinking: 5,
                total_cost: 1.99,
                total_requests: 1,
                unpriced_requests: 0,
                total_cache_creation_override: None,
                total_cache_read_override: None,
            }],
            total_cost: 1.99,
            total_tokens: 465,
            unpriced_requests: 0,
            unpriced_models: Vec::new(),
            priced_coverage_pct: None,
            truncation_note: None,
        };

        let parse_rows = |rendered: &str| -> Vec<Vec<String>> {
            rendered
                .lines()
                .filter(|line| line.starts_with('│'))
                .map(|line| {
                    line.trim_matches('│')
                        .split('│')
                        .map(|cell| cell.trim().to_string())
                        .collect()
                })
                .collect()
        };

        let narrow_cols = BreakdownCols {
            show_in: true,
            show_out: true,
            show_cw: false,
            show_cr: false,
            show_cache_hit: true,
            show_client: false,
            show_api: false,
            show_total: true,
            show_cost: true,
        };

        let compact_narrow = parse_rows(&render_compact(&report, false, narrow_cols));
        assert_eq!(
            compact_narrow[1],
            ["2026-01-01", "440", "25", "68.2%", "465", "$1.99"]
        );
        assert_eq!(
            compact_narrow[2],
            ["TOTAL", "440", "25", "68.2%", "465", "$1.99"]
        );

        let breakdown_narrow = parse_rows(&render_breakdown(&report, false, narrow_cols));
        assert_eq!(
            breakdown_narrow[1],
            ["2026-01-01", "", "440", "25", "68.2%", "465", "$1.99"]
        );
        assert_eq!(
            breakdown_narrow[2],
            ["", "gpt-5", "440", "25", "68.2%", "465", "$1.99"]
        );
        assert_eq!(
            breakdown_narrow[3],
            ["TOTAL", "", "440", "25", "68.2%", "465", "$1.99"]
        );

        let wide_cols = BreakdownCols {
            show_cw: true,
            show_cr: true,
            ..narrow_cols
        };
        let compact_wide = parse_rows(&render_compact(&report, false, wide_cols));
        assert_eq!(
            compact_wide[1],
            [
                "2026-01-01",
                "100",
                "25",
                "40",
                "300",
                "68.2%",
                "465",
                "$1.99"
            ]
        );
        assert_eq!(
            compact_wide[2],
            ["TOTAL", "100", "25", "40", "300", "68.2%", "465", "$1.99"]
        );

        let breakdown_wide = parse_rows(&render_breakdown(&report, false, wide_cols));
        assert_eq!(
            breakdown_wide[1],
            [
                "2026-01-01",
                "",
                "100",
                "25",
                "40",
                "300",
                "68.2%",
                "465",
                "$1.99"
            ]
        );
        assert_eq!(
            breakdown_wide[2],
            ["", "gpt-5", "100", "25", "40", "300", "68.2%", "465", "$1.99"]
        );
        assert_eq!(
            breakdown_wide[3],
            ["TOTAL", "", "100", "25", "40", "300", "68.2%", "465", "$1.99"]
        );
    }

    #[test]
    fn unpriced_zero_cost_renders_em_dash_and_footer_note() {
        use super::{format_unpriced_footer, render_breakdown, render_compact, BreakdownCols};
        use crate::types::{ModelUsage, PeriodSummary, Report};
        use chrono::{NaiveDate, Utc};

        let report = Report {
            period: "daily".to_string(),
            generated_at: Utc::now(),
            providers_found: vec!["custom".to_string()],
            summaries: vec![PeriodSummary {
                date: NaiveDate::from_ymd_opt(2026, 2, 1).expect("valid date"),
                label: "2026-02-01".to_string(),
                models: vec![ModelUsage {
                    model: "unknown-local-model".to_string(),
                    provider: "custom".to_string(),
                    input_tokens: 100,
                    output_tokens: 50,
                    cost_usd: 0.0,
                    request_count: 2,
                    unpriced_requests: 2,
                    ..Default::default()
                }],
                total_input: 100,
                total_output: 50,
                total_thinking: 0,
                total_cost: 0.0,
                total_requests: 2,
                unpriced_requests: 2,
                total_cache_creation_override: None,
                total_cache_read_override: None,
            }],
            total_cost: 0.0,
            total_tokens: 150,
            unpriced_requests: 2,
            unpriced_models: vec!["unknown-local-model".to_string()],
            priced_coverage_pct: Some(0.0),
            truncation_note: None,
        };

        let cols = BreakdownCols {
            show_in: true,
            show_out: true,
            show_cw: false,
            show_cr: false,
            show_cache_hit: false,
            show_client: false,
            show_api: false,
            show_total: true,
            show_cost: true,
        };

        let compact = render_compact(&report, false, cols);
        assert!(compact.contains('—'));
        assert!(!compact.contains("$0.00"));

        let breakdown = render_breakdown(&report, false, cols);
        assert!(breakdown.contains('—'));
        assert!(!breakdown.contains("$0.00"));

        let footer = format_unpriced_footer(&report).expect("footer note");
        assert!(footer.contains("2 unpriced request(s)"));
        assert!(footer.contains("unknown-local-model"));

        let md_compact =
            super::render_markdown(&report, false, &crate::config::ColumnConfig::default());
        assert!(md_compact.contains("| Date | Input |"));
        assert!(md_compact.contains("| :--- | ---: |"));
        assert!(md_compact.contains("| **TOTAL** |"));
        assert!(md_compact.contains("| — |"));
        assert!(md_compact.contains("Note: 2 unpriced request(s)"));

        let md_breakdown =
            super::render_markdown(&report, true, &crate::config::ColumnConfig::default());
        assert!(md_breakdown.contains("| Date | Model | API Provider | Client |"));
        assert!(md_breakdown.contains("unknown-local-model"));
    }

    #[test]
    fn render_budget_displays_pace_badge_and_projected_spend() {
        use crate::pacemaker::{BudgetPeriod, BudgetStatus, PaceStatus};

        let status = BudgetStatus {
            daily: Some(BudgetPeriod {
                spent: 5.0,
                limit: 100.0,
                projected_spend: None,
                pace_status: PaceStatus::EarlyWindow,
            }),
            weekly: Some(BudgetPeriod {
                spent: 50.0,
                limit: 100.0,
                projected_spend: Some(120.0),
                pace_status: PaceStatus::Ahead,
            }),
            monthly: None,
            workdays_only: false,
        };

        let rendered = super::render_budget(&status);
        assert!(rendered.contains("Daily:"));
        assert!(rendered.contains("[early]"));
        assert!(rendered.contains("proj —"));
        assert!(rendered.contains("Weekly:"));
        assert!(rendered.contains("[ahead]"));
        assert!(rendered.contains("proj $120.00"));
        assert!(!rendered.contains("(workdays)"));

        let workday_status = BudgetStatus {
            workdays_only: true,
            ..status
        };
        let workday_rendered = super::render_budget(&workday_status);
        assert!(workday_rendered.contains("(workdays)"));

        // Exact 100% spend must be flagged OVER consistently with exit codes & MCP
        let at_limit = BudgetStatus {
            daily: Some(BudgetPeriod {
                spent: 50.0,
                limit: 50.0,
                projected_spend: Some(100.0),
                pace_status: PaceStatus::Ahead,
            }),
            weekly: None,
            monthly: None,
            workdays_only: false,
        };
        assert!(super::render_budget(&at_limit).contains("OVER"));

        // Multi-byte display currency renders & aligns cleanly by visible display width
        let _eur = crate::currency::TestCurrencyGuard::set(crate::currency::CurrencySpec {
            code: "EUR".into(),
            symbol: "€".into(),
            decimals: 2,
            rate_per_usd: 0.9,
        });
        let eur_rendered = super::render_budget(&status);
        assert!(eur_rendered.contains("€4.50"));
        assert!(eur_rendered.contains("€90.00"));
        assert!(eur_rendered.contains("proj €108.00"));
        let eur_lines: Vec<&str> = eur_rendered.lines().collect();
        assert_eq!(eur_lines.len(), 2);
        let bracket_pos_0 = eur_lines[0]
            .split('[')
            .next()
            .map_or(0, super::display_width);
        let bracket_pos_1 = eur_lines[1]
            .split('[')
            .next()
            .map_or(0, super::display_width);
        assert_eq!(bracket_pos_0, bracket_pos_1);
    }

    #[test]
    fn md_cell_escapes_pipes_and_replaces_newlines() {
        assert_eq!(super::md_cell("a|b\nc\r\nd\re"), "a\\|b c d e");
    }
}
