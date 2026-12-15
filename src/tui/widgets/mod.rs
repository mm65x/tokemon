pub mod activity_profile;
pub mod bento;
pub mod budget_bar;
pub mod header;
pub mod heatmap;
pub mod spike_chart;
pub mod status_bar;
pub mod summary_cards;
pub mod usage_table;

/// Infer a display-ready API provider name for a record, falling back to `"Other"`.
#[must_use]
pub(crate) fn provider_name(record: &crate::types::Record) -> String {
    let provider = crate::display::infer_api_provider(record.model.as_deref().unwrap_or(""));
    if provider.is_empty() {
        "Other".to_string()
    } else {
        provider.to_string()
    }
}

/// Map a token count relative to `max_tokens` onto a `0..=4` visual intensity level.
#[must_use]
pub(crate) fn intensity_level(tokens: u64, max_tokens: u64) -> u8 {
    if tokens == 0 || max_tokens == 0 {
        return 0;
    }
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let level = ((tokens as f64 / max_tokens as f64).sqrt() * 4.0).ceil() as u8;
    level.clamp(1, 4)
}
