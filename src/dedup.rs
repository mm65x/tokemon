use std::collections::HashMap;

use crate::types::Record;

fn is_more_complete(candidate: &Record, existing: &Record) -> bool {
    (
        candidate.output_tokens,
        candidate.total_tokens(),
        candidate.cost_usd.is_some(),
        candidate.cache_creation_1h_tokens,
    ) > (
        existing.output_tokens,
        existing.total_tokens(),
        existing.cost_usd.is_some(),
        existing.cache_creation_1h_tokens,
    )
}

#[must_use]
pub fn deduplicate(entries: Vec<Record>) -> Vec<Record> {
    deduplicate_with_stats(entries).0
}

/// Deduplicate records while preserving first-seen slot ordering and replacing
/// earlier duplicates when a later streaming/partial chunk is strictly more
/// complete. Returns `(deduplicated, dropped_count)`.
#[must_use]
pub fn deduplicate_with_stats(entries: Vec<Record>) -> (Vec<Record>, usize) {
    let original_len = entries.len();
    let mut seen: HashMap<u64, usize> = HashMap::with_capacity(original_len);
    let mut result = Vec::with_capacity(original_len);

    for entry in entries {
        let hash = entry.dedup_hash();
        if let Some(idx) = seen.get(&hash).copied() {
            if is_more_complete(&entry, &result[idx]) {
                result[idx] = entry;
            }
        } else {
            seen.insert(hash, result.len());
            result.push(entry);
        }
    }

    let dropped = original_len.saturating_sub(result.len());
    (result, dropped)
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use chrono::{TimeZone, Utc};

    use super::*;

    fn make_streaming_record(
        msg: &str,
        req: &str,
        input: u64,
        output: u64,
        cost_usd: Option<f64>,
        cache_1h: u64,
    ) -> Record {
        Record {
            timestamp: Utc.timestamp_opt(1_700_000_000, 0).unwrap(),
            provider: Cow::Borrowed("claude-code"),
            model: Some("claude-sonnet-4-6".to_string()),
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_creation_1h_tokens: cache_1h,
            thinking_tokens: 0,
            cost_usd,
            message_id: Some(msg.to_string()),
            request_id: Some(req.to_string()),
            session_id: Some("sess-1".to_string()),
        }
    }

    #[test]
    fn streaming_chunk_progression_retains_final_at_original_index() {
        let other_before = make_streaming_record("m0", "r0", 10, 5, Some(0.01), 0);
        let chunk1 = make_streaming_record("m1", "r1", 100, 4, None, 0);
        let other_mid = make_streaming_record("m2", "r2", 20, 10, Some(0.02), 0);
        let chunk2 = make_streaming_record("m1", "r1", 100, 120, None, 0);
        let chunk3 = make_streaming_record("m1", "r1", 100, 450, Some(0.05), 0);
        let other_after = make_streaming_record("m3", "r3", 30, 15, Some(0.03), 0);

        let (deduped, dropped) = deduplicate_with_stats(vec![
            other_before,
            chunk1,
            other_mid,
            chunk2,
            chunk3,
            other_after,
        ]);

        assert_eq!(dropped, 2);
        assert_eq!(deduped.len(), 4);
        assert_eq!(deduped[0].message_id.as_deref(), Some("m0"));
        assert_eq!(deduped[1].message_id.as_deref(), Some("m1"));
        assert_eq!(deduped[1].output_tokens, 450);
        assert_eq!(deduped[1].cost_usd, Some(0.05));
        assert_eq!(deduped[2].message_id.as_deref(), Some("m2"));
        assert_eq!(deduped[3].message_id.as_deref(), Some("m3"));
    }

    #[test]
    fn out_of_order_chunks_keep_most_complete_record() {
        let complete = make_streaming_record("m1", "r1", 100, 450, Some(0.05), 0);
        let partial = make_streaming_record("m1", "r1", 100, 4, None, 0);

        let deduped = deduplicate(vec![complete, partial]);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].output_tokens, 450);
    }

    #[test]
    fn tiebreakers_prefer_total_tokens_cost_and_1h_cache() {
        // Tied output_tokens -> higher total_tokens wins
        let r_less = make_streaming_record("m1", "r1", 100, 50, None, 0);
        let r_more_input = make_streaming_record("m1", "r1", 200, 50, None, 0);
        let out = deduplicate(vec![r_less, r_more_input]);
        assert_eq!(out[0].input_tokens, 200);

        // Tied output_tokens & total_tokens -> cost_usd.is_some() wins
        let r_no_cost = make_streaming_record("m2", "r2", 100, 50, None, 0);
        let r_with_cost = make_streaming_record("m2", "r2", 100, 50, Some(0.01), 0);
        let out = deduplicate(vec![r_no_cost, r_with_cost]);
        assert_eq!(out[0].cost_usd, Some(0.01));

        // Tied output_tokens, total_tokens, cost_usd.is_some() -> higher cache_creation_1h_tokens wins
        let mut r_flat = make_streaming_record("m3", "r3", 100, 50, Some(0.01), 0);
        r_flat.cache_creation_tokens = 1000;
        let mut r_split = make_streaming_record("m3", "r3", 100, 50, Some(0.01), 600);
        r_split.cache_creation_tokens = 400;
        let out = deduplicate(vec![r_flat, r_split]);
        assert_eq!(out[0].cache_creation_1h_tokens, 600);
        assert_eq!(out[0].cache_creation_tokens, 400);
    }
}
