use std::fmt::Write as _;

use crate::display;
use crate::types::Report;

fn toon_scalar(s: &str) -> String {
    if s.contains([',', '\n', '\r', '\t', '"', '\\']) {
        let mut escaped = String::with_capacity(s.len() + 2);
        escaped.push('"');
        for ch in s.chars() {
            match ch {
                '\\' => escaped.push_str("\\\\"),
                '"' => escaped.push_str("\\\""),
                '\n' => escaped.push_str("\\n"),
                '\r' => escaped.push_str("\\r"),
                '\t' => escaped.push_str("\\t"),
                other => escaped.push(other),
            }
        }
        escaped.push('"');
        escaped
    } else {
        s.to_string()
    }
}

fn format_toon_cost(cost: f64, unpriced_requests: u64) -> String {
    if unpriced_requests > 0 && cost == 0.0 {
        "—".to_string()
    } else {
        format!("{cost:.4}")
    }
}

/// Render a [`Report`] in compact Token-Oriented Object Notation (TOON).
#[must_use]
pub fn render_toon(report: &Report, breakdown: bool) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "period: {}", report.period);
    if report.providers_found.is_empty() {
        let _ = writeln!(out, "providers[0]:");
    } else {
        let joined: Vec<String> = report
            .providers_found
            .iter()
            .map(|p| toon_scalar(p))
            .collect();
        let _ = writeln!(
            out,
            "providers[{}]: {}",
            report.providers_found.len(),
            joined.join(",")
        );
    }
    let _ = writeln!(
        out,
        "total_cost: {}",
        format_toon_cost(report.total_cost, report.unpriced_requests)
    );
    let _ = writeln!(out, "total_tokens: {}", report.total_tokens);
    if report.unpriced_requests > 0 {
        let _ = writeln!(out, "unpriced_requests: {}", report.unpriced_requests);
    }
    if !report.unpriced_models.is_empty() {
        let models: Vec<String> = report
            .unpriced_models
            .iter()
            .map(|m| toon_scalar(m))
            .collect();
        let _ = writeln!(
            out,
            "unpriced_models[{}]: {}",
            report.unpriced_models.len(),
            models.join(",")
        );
    }
    if let Some(cov) = report.priced_coverage_pct {
        let _ = writeln!(out, "priced_coverage_pct: {cov:.1}");
    }
    if let Some(ref note) = report.truncation_note {
        let _ = writeln!(out, "note: {}", toon_scalar(note));
    }

    if report.summaries.is_empty() {
        let key = if breakdown { "rows" } else { "summaries" };
        let _ = write!(out, "{key}[0]:");
        return out;
    }

    if breakdown {
        let total_rows: usize = report.summaries.iter().map(|s| s.models.len()).sum();
        let _ = writeln!(
            out,
            "rows[{total_rows}]{{date,model,api_provider,client,input,output,cache_write,cache_read,thinking,total_tokens,cost}}:"
        );
        for s in &report.summaries {
            for m in &s.models {
                let _ = writeln!(
                    out,
                    "  {},{},{},{},{},{},{},{},{},{},{}",
                    toon_scalar(&s.label),
                    toon_scalar(&display::display_model(&m.model)),
                    toon_scalar(display::infer_api_provider(m.effective_raw_model())),
                    toon_scalar(&display::display_client(&m.provider)),
                    m.input_tokens,
                    m.output_tokens,
                    m.cache_creation_tokens,
                    m.cache_read_tokens,
                    m.thinking_tokens,
                    m.total_tokens(),
                    format_toon_cost(m.cost_usd, m.unpriced_requests),
                );
            }
        }
    } else {
        let _ = writeln!(
            out,
            "summaries[{}]{{date,input,output,cache_write,cache_read,thinking,total_tokens,cost}}:",
            report.summaries.len()
        );
        for s in &report.summaries {
            let cw = s.total_cache_creation();
            let cr = s.total_cache_read();
            let total = s.total_input + s.total_output + cw + cr + s.total_thinking;
            let _ = writeln!(
                out,
                "  {},{},{},{},{},{},{},{}",
                toon_scalar(&s.label),
                s.total_input,
                s.total_output,
                cw,
                cr,
                s.total_thinking,
                total,
                format_toon_cost(s.total_cost, s.unpriced_requests),
            );
        }
    }

    out.trim_end().to_string()
}

pub fn print_toon(report: &Report, breakdown: bool) {
    println!("{}", render_toon(report, breakdown));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ModelUsage, PeriodSummary};
    use chrono::{NaiveDate, Utc};

    #[test]
    fn renders_compact_and_breakdown_toon() {
        let report = Report {
            period: "daily".to_string(),
            generated_at: Utc::now(),
            providers_found: vec!["claude-code".to_string()],
            summaries: vec![PeriodSummary {
                date: NaiveDate::from_ymd_opt(2026, 4, 1).unwrap(),
                label: "2026-04-01".to_string(),
                models: vec![ModelUsage {
                    model: "claude-opus-4-6".to_string(),
                    raw_model: "claude-opus-4-6".to_string(),
                    provider: "claude-code".to_string(),
                    input_tokens: 100,
                    output_tokens: 50,
                    cache_read_tokens: 20,
                    cache_creation_tokens: 10,
                    thinking_tokens: 5,
                    cost_usd: 0.25,
                    request_count: 1,
                    unpriced_requests: 0,
                }],
                total_input: 100,
                total_output: 50,
                total_thinking: 5,
                total_cost: 0.25,
                total_requests: 1,
                unpriced_requests: 0,
                total_cache_creation_override: None,
                total_cache_read_override: None,
            }],
            total_cost: 0.25,
            total_tokens: 185,
            unpriced_requests: 0,
            unpriced_models: Vec::new(),
            priced_coverage_pct: Some(100.0),
            truncation_note: None,
        };

        let compact = render_toon(&report, false);
        assert!(compact.contains("period: daily"));
        assert!(compact.contains("providers[1]: claude-code"));
        assert!(compact.contains(
            "summaries[1]{date,input,output,cache_write,cache_read,thinking,total_tokens,cost}:"
        ));
        assert!(compact.contains("  2026-04-01,100,50,10,20,5,185,0.2500"));

        let breakdown = render_toon(&report, true);
        assert!(breakdown.contains(
            "rows[1]{date,model,api_provider,client,input,output,cache_write,cache_read,thinking,total_tokens,cost}:"
        ));
        assert!(breakdown
            .contains("  2026-04-01,opus-4-6,Anthropic,Claude Code,100,50,10,20,5,185,0.2500"));
    }

    #[test]
    fn toon_scalar_escapes_backslashes_quotes_and_control_chars() {
        assert_eq!(toon_scalar("plain-text"), "plain-text");
        assert_eq!(
            toon_scalar("a\\b\"c\nd\re\tf,g"),
            "\"a\\\\b\\\"c\\nd\\re\\tf,g\""
        );
    }
}
