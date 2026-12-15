use std::collections::HashMap;

use crate::types::Record;

enum HashBucket {
    Single(usize),
    Multi(Vec<usize>),
}

impl HashBucket {
    fn find_match(&self, result: &[Record], entry: &Record) -> Option<usize> {
        match self {
            Self::Single(idx) => result[*idx].same_dedup_identity(entry).then_some(*idx),
            Self::Multi(indices) => indices
                .iter()
                .copied()
                .find(|&idx| result[idx].same_dedup_identity(entry)),
        }
    }

    fn push(&mut self, new_idx: usize) {
        match self {
            Self::Single(existing) => {
                let first = *existing;
                *self = Self::Multi(vec![first, new_idx]);
            }
            Self::Multi(indices) => indices.push(new_idx),
        }
    }
}

fn has_positive_cost(record: &Record) -> bool {
    record.cost_usd.is_some_and(|c| c > 0.0)
}

fn is_more_complete(candidate: &Record, existing: &Record) -> bool {
    (
        candidate.output_tokens,
        candidate.total_tokens(),
        has_positive_cost(candidate),
        candidate.cost_usd.is_some(),
        candidate.cache_creation_1h_tokens,
    ) > (
        existing.output_tokens,
        existing.total_tokens(),
        has_positive_cost(existing),
        existing.cost_usd.is_some(),
        existing.cache_creation_1h_tokens,
    )
}

fn merge_missing_metadata(winner: &mut Record, loser: &Record) {
    if (!has_positive_cost(winner) && has_positive_cost(loser))
        || (winner.cost_usd.is_none() && loser.cost_usd.is_some())
    {
        winner.cost_usd = loser.cost_usd;
    }

    let winner_model_missing = winner.model.as_deref().is_none_or(|m| m.trim().is_empty());
    if winner_model_missing {
        if let Some(ref model) = loser.model {
            if !model.trim().is_empty() {
                winner.model = Some(model.clone());
            }
        }
    }

    let winner_session_missing = winner
        .session_id
        .as_deref()
        .is_none_or(|s| s.trim().is_empty());
    if winner_session_missing {
        if let Some(ref session_id) = loser.session_id {
            if !session_id.trim().is_empty() {
                winner.session_id = Some(session_id.clone());
            }
        }
    }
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
    deduplicate_with_hash_fn(entries, Record::dedup_hash)
}

fn deduplicate_with_hash_fn<F>(entries: Vec<Record>, mut hash_fn: F) -> (Vec<Record>, usize)
where
    F: FnMut(&Record) -> u64,
{
    let original_len = entries.len();
    let mut seen: HashMap<u64, HashBucket> = HashMap::with_capacity(original_len);
    let mut result: Vec<Record> = Vec::with_capacity(original_len);

    for mut entry in entries {
        let hash = hash_fn(&entry);
        if let Some(bucket) = seen.get_mut(&hash) {
            if let Some(idx) = bucket.find_match(&result, &entry) {
                if is_more_complete(&entry, &result[idx]) {
                    merge_missing_metadata(&mut entry, &result[idx]);
                    result[idx] = entry;
                } else {
                    merge_missing_metadata(&mut result[idx], &entry);
                }
            } else {
                let new_idx = result.len();
                bucket.push(new_idx);
                result.push(entry);
            }
        } else {
            seen.insert(hash, HashBucket::Single(result.len()));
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

    #[test]
    fn positive_cost_outranks_zero_cost_and_merges_missing_metadata() {
        // Positive cost beats Some(0.0) when tokens tie
        let r_zero_cost = make_streaming_record("m1", "r1", 100, 50, Some(0.0), 0);
        let r_pos_cost = make_streaming_record("m1", "r1", 100, 50, Some(0.04), 0);
        let out = deduplicate(vec![r_zero_cost, r_pos_cost]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].cost_usd, Some(0.04));

        // When a later chunk with higher output_tokens replaces an earlier chunk
        // that carried positive cost, model, and session_id, preserve those fields.
        let earlier = make_streaming_record("m2", "r2", 100, 20, Some(0.07), 0);
        let mut later = make_streaming_record("m2", "r2", 100, 200, Some(0.0), 0);
        later.model = None;
        later.session_id = None;

        let out = deduplicate(vec![earlier, later]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].output_tokens, 200);
        assert_eq!(out[0].cost_usd, Some(0.07));
        assert_eq!(out[0].model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(out[0].session_id.as_deref(), Some("sess-1"));
    }

    #[test]
    fn hash_collision_never_drops_distinct_records() {
        let a = make_streaming_record("m1", "r1", 100, 50, Some(0.01), 0);
        let b = make_streaming_record("m2", "r2", 200, 75, Some(0.02), 0);
        let a_dup = make_streaming_record("m1", "r1", 100, 120, Some(0.03), 0);

        // Force every record into the same 64-bit hash bucket
        let (deduped, dropped) = deduplicate_with_hash_fn(vec![a, b, a_dup], |_| 0xDEAD_BEEF);
        assert_eq!(dropped, 1);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].message_id.as_deref(), Some("m1"));
        assert_eq!(deduped[0].output_tokens, 120);
        assert_eq!(deduped[1].message_id.as_deref(), Some("m2"));
        assert_eq!(deduped[1].output_tokens, 75);
    }
}
