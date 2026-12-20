use std::path::Path;
use tokemon::source::Source;
use tokemon::types::Record;

#[test]
fn test_claude_code_parse_fixture() {
    let provider = tokemon::source::claude_code::ClaudeCodeSource::new();
    let path = Path::new("tests/fixtures/claude_sample.jsonl");
    let entries = provider.parse_file(path).unwrap();

    // Should have 3 assistant entries (last one is a duplicate of req_003/msg_003)
    // But parse_file doesn't dedup - that happens in parse_all
    assert_eq!(entries.len(), 4);

    // First entry
    assert_eq!(entries[0].provider, "claude-code");
    assert_eq!(
        entries[0].model.as_deref(),
        Some("claude-opus-4-1-20250805")
    );
    assert_eq!(entries[0].input_tokens, 100);
    assert_eq!(entries[0].output_tokens, 50);
    assert_eq!(entries[0].cache_creation_tokens, 500);
    assert_eq!(entries[0].cache_read_tokens, 0);
    assert_eq!(entries[0].request_id.as_deref(), Some("req_001"));
    assert_eq!(entries[0].message_id.as_deref(), Some("msg_001"));

    // Second entry
    assert_eq!(entries[1].input_tokens, 200);
    assert_eq!(entries[1].output_tokens, 150);
    assert_eq!(entries[1].cache_read_tokens, 400);

    // Third entry - different model, different day
    assert_eq!(
        entries[2].model.as_deref(),
        Some("claude-sonnet-4-20250514")
    );
    assert_eq!(entries[2].input_tokens, 50);
}

#[test]
fn test_claude_code_dedup() {
    let provider = tokemon::source::claude_code::ClaudeCodeSource::new();
    let path = Path::new("tests/fixtures/claude_sample.jsonl");
    let entries = provider.parse_file(path).unwrap();

    // Before dedup: 4 entries (duplicate msg_003:req_003)
    assert_eq!(entries.len(), 4);

    let deduped = tokemon::dedup::deduplicate(entries);
    // After dedup: 3 entries (duplicate removed)
    assert_eq!(deduped.len(), 3);
}

#[test]
fn test_codex_parse_fixture() {
    let provider = tokemon::source::codex::CodexSource::new();
    let path = Path::new("tests/fixtures/codex_sample.jsonl");
    let entries = provider.parse_file(path).unwrap();

    assert_eq!(entries.len(), 2);

    // First token_count: input=300, cached=50, so actual_input=250
    assert_eq!(entries[0].provider, "codex");
    assert_eq!(entries[0].model.as_deref(), Some("gpt-5-codex"));
    assert_eq!(entries[0].input_tokens, 250); // 300 - 50 cached
    assert_eq!(entries[0].output_tokens, 100);
    assert_eq!(entries[0].cache_read_tokens, 50);

    // Second: input=500, cached=100, actual=400
    assert_eq!(entries[1].input_tokens, 400);
    assert_eq!(entries[1].output_tokens, 200);
    assert_eq!(entries[1].cache_read_tokens, 100);
}

#[test]
fn test_gemini_parse_fixture() {
    let provider = tokemon::source::gemini::GeminiSource::new();
    let path = Path::new("tests/fixtures/gemini_sample.json");
    let entries = provider.parse_file(path).unwrap();

    assert_eq!(entries.len(), 2);

    assert_eq!(entries[0].provider, "gemini");
    assert_eq!(entries[0].model.as_deref(), Some("gemini-2.5-flash"));
    assert_eq!(entries[0].input_tokens, 150);
    assert_eq!(entries[0].output_tokens, 75);
    assert_eq!(entries[0].cache_read_tokens, 30);
    assert_eq!(entries[0].thinking_tokens, 20);

    assert_eq!(entries[1].input_tokens, 200);
    assert_eq!(entries[1].thinking_tokens, 50);
}

#[test]
fn test_cline_parse_fixture() {
    let provider = tokemon::source::cline::ClineSource::new();
    let path = Path::new("tests/fixtures/cline_sample.json");
    let entries = provider.parse_file(path).unwrap();

    assert_eq!(entries.len(), 2);

    assert_eq!(entries[0].provider, "cline");
    assert_eq!(entries[0].input_tokens, 500);
    assert_eq!(entries[0].output_tokens, 200);
    assert_eq!(entries[0].cache_creation_tokens, 100);
    assert_eq!(entries[0].cache_read_tokens, 50);
    assert_eq!(entries[0].cost_usd, Some(0.015));

    assert_eq!(entries[1].input_tokens, 800);
    assert_eq!(entries[1].cost_usd, Some(0.025));
}

#[test]
fn test_continue_parse_fixture() {
    let provider = tokemon::source::continue_dev::ContinueSource::new();
    let path = Path::new("tests/fixtures/continue_tokens.jsonl");
    let entries = provider.parse_file(path).unwrap();

    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].provider, "continue");
    assert_eq!(
        entries[0].model.as_deref(),
        Some("anthropic/claude-sonnet-4")
    );
    assert_eq!(entries[0].input_tokens, 1_234);
    assert_eq!(entries[0].output_tokens, 321);
    assert_eq!(entries[1].model.as_deref(), Some("vertexai.gemini-2.5-pro"));
    assert_eq!(entries[1].input_tokens, 800);
    assert_eq!(entries[1].output_tokens, 200);
}

#[test]
fn test_daily_aggregation() {
    let provider = tokemon::source::claude_code::ClaudeCodeSource::new();
    let path = Path::new("tests/fixtures/claude_sample.jsonl");
    let entries = provider.parse_file(path).unwrap();
    let entries = tokemon::dedup::deduplicate(entries);

    let summaries = tokemon::rollup::aggregate_daily(&entries);

    // Should have 2 days: 2026-02-20 and 2026-02-21
    assert_eq!(summaries.len(), 2);

    // First day: 2 entries (opus model)
    assert_eq!(summaries[0].total_requests, 2);
    assert_eq!(summaries[0].total_input, 300); // 100 + 200

    // Second day: 1 entry (sonnet model)
    assert_eq!(summaries[1].total_requests, 1);
    assert_eq!(summaries[1].total_input, 50);
}

#[test]
fn test_date_filtering() {
    use chrono::NaiveDate;

    let provider = tokemon::source::claude_code::ClaudeCodeSource::new();
    let path = Path::new("tests/fixtures/claude_sample.jsonl");
    let entries = provider.parse_file(path).unwrap();

    let since = NaiveDate::from_ymd_opt(2026, 2, 21);
    let filtered = tokemon::rollup::filter_by_date(entries, since, None);

    // Only entries from Feb 21 should remain
    assert_eq!(filtered.len(), 2); // 2 entries on that day (including duplicate)
    for entry in &filtered {
        assert_eq!(entry.timestamp.date_naive().to_string(), "2026-02-21");
    }
}

#[test]
fn test_usage_entry_total_tokens() {
    use chrono::Utc;
    use tokemon::types::Record;

    let entry = Record {
        timestamp: Utc::now(),
        provider: "test".to_string().into(),
        model: None,
        input_tokens: 100,
        output_tokens: 50,
        cache_read_tokens: 30,
        cache_creation_tokens: 20,
        cache_creation_1h_tokens: 0,
        thinking_tokens: 10,
        cost_usd: None,
        message_id: None,
        request_id: None,
        session_id: None,
    };

    assert_eq!(entry.total_tokens(), 210);
}

#[test]
fn test_dedup_key_generation() {
    use chrono::Utc;
    use tokemon::types::Record;

    let entry_both = Record {
        timestamp: Utc::now(),
        provider: "test".to_string().into(),
        model: Some("model-a".to_string()),
        input_tokens: 100,
        output_tokens: 50,
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
        cache_creation_1h_tokens: 0,
        thinking_tokens: 0,
        cost_usd: None,
        message_id: Some("msg_1".to_string()),
        request_id: Some("req_1".to_string()),
        session_id: None,
    };
    assert_eq!(entry_both.dedup_key(), "msg_1\0req_1".to_string());

    let entry_msg_only = Record {
        message_id: Some("msg_2".to_string()),
        request_id: None,
        ..entry_both.clone()
    };
    assert_eq!(
        entry_msg_only.dedup_key(),
        "msg_2\0model-a\0100\050\00\00\00\00".to_string()
    );

    let entry_none = Record {
        message_id: None,
        request_id: None,
        ..entry_both.clone()
    };
    // Content-based dedup key includes timestamp, provider, model, tokens
    let key = entry_none.dedup_key();
    assert!(key.contains("test"));
    assert!(key.contains("model-a"));
    assert!(key.contains("100"));
    assert!(key.contains("50"));
}

// --- Session aggregation tests ---

fn make_record(
    provider: &str,
    model: &str,
    timestamp: &str,
    input: u64,
    output: u64,
    cost: f64,
    session_id: Option<&str>,
) -> Record {
    Record {
        timestamp: chrono::DateTime::parse_from_rfc3339(timestamp)
            .unwrap()
            .to_utc(),
        provider: provider.to_string().into(),
        model: Some(model.to_string()),
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
        cache_creation_1h_tokens: 0,
        thinking_tokens: 0,
        cost_usd: Some(cost),
        message_id: None,
        request_id: None,
        session_id: session_id.map(String::from),
    }
}

#[test]
fn test_aggregate_by_session_basic() {
    let entries = vec![
        make_record(
            "claude-code",
            "claude-opus-4-1-20250805",
            "2026-02-20T10:00:00Z",
            100,
            50,
            1.0,
            Some("sess-aaa"),
        ),
        make_record(
            "claude-code",
            "claude-opus-4-1-20250805",
            "2026-02-20T11:00:00Z",
            200,
            100,
            2.0,
            Some("sess-aaa"),
        ),
        make_record(
            "claude-code",
            "claude-sonnet-4-20250514",
            "2026-02-21T09:00:00Z",
            50,
            25,
            0.5,
            Some("sess-bbb"),
        ),
    ];

    let sessions = tokemon::rollup::aggregate_by_session(&entries);

    assert_eq!(sessions.len(), 2);

    // Sorted by cost descending: sess-aaa ($3.0) before sess-bbb ($0.5)
    assert_eq!(sessions[0].session_id, "sess-aaa");
    assert_eq!(sessions[0].cost, 3.0);
    assert_eq!(sessions[0].input_tokens, 300);
    assert_eq!(sessions[0].output_tokens, 150);
    assert_eq!(sessions[0].total_tokens, 450);
    assert_eq!(sessions[0].client, "Claude Code");
    assert_eq!(sessions[0].dominant_model, "opus-4-1");
    assert_eq!(sessions[0].date.to_string(), "2026-02-20");

    assert_eq!(sessions[1].session_id, "sess-bbb");
    assert_eq!(sessions[1].cost, 0.5);
    assert_eq!(sessions[1].dominant_model, "sonnet-4");
}

#[test]
fn test_aggregate_by_session_skips_no_session_id() {
    let entries = vec![
        make_record(
            "claude-code",
            "claude-opus-4-1",
            "2026-02-20T10:00:00Z",
            100,
            50,
            1.0,
            Some("sess-aaa"),
        ),
        make_record(
            "claude-code",
            "claude-opus-4-1",
            "2026-02-20T11:00:00Z",
            200,
            100,
            2.0,
            None,
        ),
    ];

    let sessions = tokemon::rollup::aggregate_by_session(&entries);

    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "sess-aaa");
}

#[test]
fn test_aggregate_by_session_dominant_model() {
    // Session with two models: opus has more tokens
    let entries = vec![
        make_record(
            "claude-code",
            "claude-opus-4-1-20250805",
            "2026-02-20T10:00:00Z",
            1000,
            500,
            5.0,
            Some("sess-mixed"),
        ),
        make_record(
            "claude-code",
            "claude-sonnet-4-20250514",
            "2026-02-20T11:00:00Z",
            100,
            50,
            0.5,
            Some("sess-mixed"),
        ),
    ];

    let sessions = tokemon::rollup::aggregate_by_session(&entries);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].dominant_model, "opus-4-1");
}

#[test]
fn test_aggregate_by_session_empty() {
    let entries: Vec<Record> = vec![];
    let sessions = tokemon::rollup::aggregate_by_session(&entries);
    assert!(sessions.is_empty());
}

#[test]
fn test_aggregate_by_session_date_is_earliest() {
    let entries = vec![
        make_record(
            "claude-code",
            "claude-opus-4-1",
            "2026-02-22T15:00:00Z",
            100,
            50,
            1.0,
            Some("sess-x"),
        ),
        make_record(
            "claude-code",
            "claude-opus-4-1",
            "2026-02-20T09:00:00Z",
            200,
            100,
            2.0,
            Some("sess-x"),
        ),
    ];

    let sessions = tokemon::rollup::aggregate_by_session(&entries);
    assert_eq!(sessions[0].date.to_string(), "2026-02-20");
}

#[test]
fn test_session_from_fixture() {
    let provider = tokemon::source::claude_code::ClaudeCodeSource::new();
    let path = Path::new("tests/fixtures/claude_sample.jsonl");
    let entries = provider.parse_file(path).unwrap();
    let entries = tokemon::dedup::deduplicate(entries);

    // All entries get session_id = "claude_sample" from file stem
    assert!(entries
        .iter()
        .all(|e| e.session_id.as_deref() == Some("claude_sample")));

    let sessions = tokemon::rollup::aggregate_by_session(&entries);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "claude_sample");
    assert_eq!(sessions[0].total_tokens, 650 + 750 + 175); // three entries' totals
}

#[test]
fn test_cli_sandbox_isolation_with_tokemon_home() {
    use std::fs;
    use std::process::Command;

    let sandbox = tempfile::tempdir().expect("create temp sandbox");
    let home = sandbox.path();

    // Seed a Claude Code session inside the isolated TOKEMON_HOME
    let session_dir = home.join(".claude/projects/demo");
    fs::create_dir_all(&session_dir).expect("create session dir");
    fs::copy(
        "tests/fixtures/claude_sample.jsonl",
        session_dir.join("session.jsonl"),
    )
    .expect("copy fixture");

    let bin = env!("CARGO_BIN_EXE_tokemon");

    let init_out = Command::new(bin)
        .arg("init")
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon init");
    assert!(
        init_out.status.success(),
        "tokemon init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    assert!(
        home.join(".config/tokemon/config.toml").is_file(),
        "expected isolated config.toml inside TOKEMON_HOME"
    );

    let discover_out = Command::new(bin)
        .arg("discover")
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon discover");
    assert!(
        discover_out.status.success(),
        "tokemon discover failed: {}",
        String::from_utf8_lossy(&discover_out.stderr)
    );
    let discover_stdout = String::from_utf8_lossy(&discover_out.stdout);
    assert!(
        discover_stdout.contains("Claude Code") && discover_stdout.contains("Found"),
        "expected Claude Code to be discovered in sandbox, got:\n{discover_stdout}"
    );

    let report_out = Command::new(bin)
        .args(["report", "--offline", "--json"])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon report");
    assert!(
        report_out.status.success(),
        "tokemon report failed: {}",
        String::from_utf8_lossy(&report_out.stderr)
    );
    assert!(
        home.join(".cache/tokemon/usage.db").is_file(),
        "expected isolated usage.db inside TOKEMON_HOME"
    );

    let report: serde_json::Value =
        serde_json::from_slice(&report_out.stdout).expect("parse report JSON");
    assert_eq!(report["total_tokens"].as_u64(), Some(1575));
    assert_eq!(
        report["providers_found"],
        serde_json::json!(["claude-code"])
    );
}

/// Encode a `gen_metadata` row (protobuf) the way Antigravity writes it.
fn antigravity_generation(steps: &[u64], model_id: &str) -> Vec<u8> {
    fn varint(mut v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (v & 0x7F) as u8;
            v >>= 7;
            if v == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    }
    fn len_field(number: u64, payload: &[u8]) -> Vec<u8> {
        let mut out = varint(number << 3 | 2);
        out.extend(varint(payload.len() as u64));
        out.extend_from_slice(payload);
        out
    }
    let packed: Vec<u8> = steps.iter().flat_map(|s| varint(*s)).collect();
    let mut blob = len_field(2, &packed);
    blob.extend(len_field(1, &len_field(19, model_id.as_bytes())));
    blob
}

#[test]
fn test_cli_antigravity_model_from_conversation_db_and_cache_upgrade() {
    use std::fs;
    use std::process::Command;

    let sandbox = tempfile::tempdir().expect("create temp sandbox");
    let home = sandbox.path();
    let gemini = home.join(".gemini/antigravity");

    let logs = gemini.join("brain/conv-1/.system_generated/logs");
    fs::create_dir_all(&logs).expect("create transcript dir");
    fs::write(
        logs.join("transcript.jsonl"),
        concat!(
            r#"{"step_index":4,"type":"PLANNER_RESPONSE","created_at":"2026-01-01T00:00:05Z","input_tokens":100,"output_tokens":20,"cache_read_tokens":30}"#,
            "\n"
        ),
    )
    .expect("write transcript");

    let bin = env!("CARGO_BIN_EXE_tokemon");
    let report = || -> serde_json::Value {
        let out = Command::new(bin)
            .args(["report", "--offline", "--json", "--no-cost"])
            .env("TOKEMON_HOME", home)
            .env_remove("TOKEMON_CACHE_DIR")
            .env_remove("TOKEMON_CONFIG_DIR")
            .output()
            .expect("run tokemon report");
        assert!(
            out.status.success(),
            "tokemon report failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("parse report JSON")
    };
    let models = |report: &serde_json::Value| -> Vec<String> {
        report["summaries"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["models"].as_array().unwrap().iter())
            .map(|m| m["model"].as_str().unwrap().to_string())
            .collect()
    };

    // No conversation database yet: the transcript is cached without a model.
    let first = report();
    assert_eq!(first["total_tokens"].as_u64(), Some(150));
    assert_eq!(models(&first), vec!["unknown"]);

    // The database appears without the transcript changing. A cache written by
    // an older release (before parser versions existed) must be rebuilt.
    let conversations = gemini.join("conversations");
    fs::create_dir_all(&conversations).expect("create conversations dir");
    let db = rusqlite::Connection::open(conversations.join("conv-1.db")).expect("create db");
    db.execute_batch("CREATE TABLE gen_metadata (idx integer, data blob, PRIMARY KEY (idx));")
        .expect("create table");
    db.execute(
        "INSERT INTO gen_metadata (idx, data) VALUES (0, ?1)",
        rusqlite::params![antigravity_generation(&[4, 5], "gemini-4-hydrogen")],
    )
    .expect("insert generation");
    drop(db);

    let cache =
        rusqlite::Connection::open(home.join(".cache/tokemon/usage.db")).expect("open cache");
    cache
        .execute(
            "DELETE FROM cache_meta WHERE key LIKE 'parser_version:%'",
            [],
        )
        .expect("simulate cache from an older release");
    drop(cache);

    let second = report();
    assert_eq!(
        second["total_tokens"].as_u64(),
        Some(150),
        "tokens must not change"
    );
    assert_eq!(models(&second), vec!["gemini-4-hydrogen"]);
}

#[test]
fn test_cli_date_filtering_with_cache_and_fallback_and_config_defaults() {
    use std::fs;
    use std::process::Command;

    let sandbox = tempfile::tempdir().expect("create temp sandbox");
    let home = sandbox.path();

    // Seed two Claude Code entries on different dates (2026-01-10 and 2026-01-20)
    let session_dir = home.join(".claude/projects/demo");
    fs::create_dir_all(&session_dir).expect("create session dir");
    fs::write(
        session_dir.join("multi.jsonl"),
        concat!(
            r#"{"type":"assistant","timestamp":"2026-01-10T12:00:00Z","message":{"id":"m1","model":"claude-sonnet-4-20250514","usage":{"input_tokens":100,"output_tokens":50}}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-01-20T12:00:00Z","message":{"id":"m2","model":"claude-sonnet-4-20250514","usage":{"input_tokens":200,"output_tokens":100}}}"#,
            "\n"
        ),
    )
    .expect("write fixture");

    let bin = env!("CARGO_BIN_EXE_tokemon");

    // 1. Date filtering with normal SQLite cache (--since and --until)
    let out = Command::new(bin)
        .args([
            "report",
            "--offline",
            "--no-cost",
            "--json",
            "--since",
            "2026-01-15",
            "--until",
            "2026-01-25",
        ])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon report");
    assert!(out.status.success());
    let rep: serde_json::Value = serde_json::from_slice(&out.stdout).expect("parse json");
    assert_eq!(rep["total_tokens"].as_u64(), Some(300));

    // 2. Date filtering when cache is unavailable (TOKEMON_CACHE_DIR points to a regular file)
    let bad_cache = home.join("not-a-dir");
    fs::write(&bad_cache, "block cache dir").expect("write blocker file");
    let fallback_out = Command::new(bin)
        .args([
            "report",
            "--offline",
            "--no-cost",
            "--json",
            "--since",
            "2026-01-01",
            "--until",
            "2026-01-15",
        ])
        .env("TOKEMON_HOME", home)
        .env("TOKEMON_CACHE_DIR", &bad_cache)
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon report fallback");
    assert!(fallback_out.status.success());
    let fb_rep: serde_json::Value =
        serde_json::from_slice(&fallback_out.stdout).expect("parse fallback json");
    assert_eq!(fb_rep["total_tokens"].as_u64(), Some(150));

    // 3. Config default_command = "weekly" and default_format = "json" work without CLI flags
    let cfg_dir = home.join(".config/tokemon");
    fs::create_dir_all(&cfg_dir).expect("create config dir");
    fs::write(
        cfg_dir.join("config.toml"),
        "default_command = \"weekly\"\ndefault_format = \"json\"\n",
    )
    .expect("write config.toml");

    let cfg_out = Command::new(bin)
        .args(["report", "--offline", "--no-cost"])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon report with config defaults");
    assert!(cfg_out.status.success());
    let cfg_rep: serde_json::Value =
        serde_json::from_slice(&cfg_out.stdout).expect("parse config-default json");
    assert_eq!(cfg_rep["period"].as_str(), Some("weekly"));
    assert_eq!(cfg_rep["total_tokens"].as_u64(), Some(450));
}

#[test]
fn test_cli_flags_across_subcommands_date_provider_order_and_mcp() {
    use std::fs;
    use std::io::Write;
    use std::process::{Command, Stdio};

    let sandbox = tempfile::tempdir().expect("create temp sandbox");
    let home = sandbox.path();

    // Seed two providers (claude-code and antigravity) across 3 dates,
    // including entries today so status has matching records.
    let today = chrono::Utc::now().date_naive();
    let yesterday = today - chrono::Duration::days(1);
    let older = today - chrono::Duration::days(10);

    let claude_dir = home.join(".claude/projects/demo");
    fs::create_dir_all(&claude_dir).expect("create claude dir");
    fs::write(
        claude_dir.join("sess-a.jsonl"),
        format!(
            concat!(
                "{{\"type\":\"assistant\",\"timestamp\":\"{older}T12:00:00Z\",\"message\":{{\"id\":\"c1\",\"model\":\"claude-sonnet-4-20250514\",\"usage\":{{\"input_tokens\":100,\"output_tokens\":20}}}}}}\n",
                "{{\"type\":\"assistant\",\"timestamp\":\"{today}T10:00:00Z\",\"message\":{{\"id\":\"c2\",\"model\":\"claude-sonnet-4-20250514\",\"usage\":{{\"input_tokens\":200,\"output_tokens\":40}}}}}}\n",
            ),
            older = older,
            today = today,
        ),
    )
    .expect("write claude fixture");

    let agy_logs = home.join(".gemini/antigravity/brain/sess-b/.system_generated/logs");
    fs::create_dir_all(&agy_logs).expect("create antigravity dir");
    fs::write(
        agy_logs.join("transcript.jsonl"),
        format!(
            concat!(
                "{{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"{yesterday}T15:00:00Z\",\"input_tokens\":300,\"output_tokens\":50}}\n",
                "{{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"{today}T11:00:00Z\",\"input_tokens\":400,\"output_tokens\":60}}\n",
            ),
            yesterday = yesterday,
            today = today,
        ),
    )
    .expect("write antigravity fixture");

    let bin = env!("CARGO_BIN_EXE_tokemon");
    let run = |args: &[&str]| -> Vec<u8> {
        let out = Command::new(bin)
            .args(args)
            .env("TOKEMON_HOME", home)
            .env_remove("TOKEMON_CACHE_DIR")
            .env_remove("TOKEMON_CONFIG_DIR")
            .output()
            .expect("run tokemon");
        assert!(
            out.status.success(),
            "tokemon {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };

    // 1. report: --since only, --until only, inverted range, -p filter, -o desc
    let since_only: serde_json::Value = serde_json::from_slice(&run(&[
        "report",
        "--offline",
        "--no-cost",
        "--json",
        "--since",
        &yesterday.to_string(),
    ]))
    .unwrap();
    assert_eq!(since_only["total_tokens"].as_u64(), Some(350 + 240 + 460));

    let until_only: serde_json::Value = serde_json::from_slice(&run(&[
        "report",
        "--offline",
        "--no-cost",
        "--json",
        "--until",
        &yesterday.to_string(),
    ]))
    .unwrap();
    assert_eq!(until_only["total_tokens"].as_u64(), Some(120 + 350));

    let inverted: serde_json::Value = serde_json::from_slice(&run(&[
        "report",
        "--offline",
        "--no-cost",
        "--json",
        "--since",
        &today.to_string(),
        "--until",
        &older.to_string(),
    ]))
    .unwrap();
    assert_eq!(inverted["total_tokens"].as_u64(), Some(0));

    let provider_filtered: serde_json::Value = serde_json::from_slice(&run(&[
        "report",
        "--offline",
        "--no-cost",
        "--json",
        "-p",
        "antigravity",
    ]))
    .unwrap();
    assert_eq!(provider_filtered["total_tokens"].as_u64(), Some(350 + 460));
    assert_eq!(
        provider_filtered["providers_found"],
        serde_json::json!(["antigravity"])
    );

    let desc_rep: serde_json::Value = serde_json::from_slice(&run(&[
        "report",
        "--offline",
        "--no-cost",
        "--json",
        "-o",
        "desc",
    ]))
    .unwrap();
    let desc_dates: Vec<&str> = desc_rep["summaries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["date"].as_str().unwrap())
        .collect();
    assert_eq!(
        desc_dates,
        vec![today.to_string(), yesterday.to_string(), older.to_string()]
    );

    // 2. status --json: honors --since, --until, -p, and --frequency
    let status_out: serde_json::Value = serde_json::from_slice(&run(&[
        "status",
        "--json",
        "--offline",
        "--no-cost",
        "-f",
        "monthly",
        "-p",
        "claude-code",
        "--since",
        &today.to_string(),
        "--until",
        &today.to_string(),
    ]))
    .unwrap();
    assert_eq!(status_out["scope"]["frequency"].as_str(), Some("monthly"));
    assert_eq!(
        status_out["version"].as_str(),
        Some(env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(status_out["total_tokens"].as_u64(), Some(240));
    assert_eq!(status_out["providers"], serde_json::json!(["claude-code"]));

    // 3. status (one-line): --since later than month-start narrows totals, even in fallback mode
    let bad_cache = home.join("not-a-dir");
    fs::write(&bad_cache, "block cache").unwrap();
    let sl_out = Command::new(bin)
        .args([
            "status",
            "--offline",
            "--no-cost",
            "-f",
            "monthly",
            "--since",
            &today.to_string(),
        ])
        .env("TOKEMON_HOME", home)
        .env("TOKEMON_CACHE_DIR", &bad_cache)
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run status one-line fallback");
    assert!(sl_out.status.success());
    let sl_text = String::from_utf8_lossy(&sl_out.stdout);
    assert!(
        sl_text.contains("700"),
        "expected today's 700 tokens (240+460) in status output, got: {sl_text}"
    );
    let legacy = Command::new(bin).arg("statusline").output().unwrap();
    assert!(!legacy.status.success(), "statusline should be removed");

    // 4. sessions: --since/--until, -p, --top 1, and --csv
    let sess_json: serde_json::Value = serde_json::from_slice(&run(&[
        "sessions",
        "--offline",
        "--no-cost",
        "--json",
        "--since",
        &today.to_string(),
        "--top",
        "1",
    ]))
    .unwrap();
    assert_eq!(sess_json["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(sess_json["total_tokens"].as_u64(), Some(460));

    let sess_csv = String::from_utf8(run(&[
        "sessions",
        "--offline",
        "--no-cost",
        "--csv",
        "-p",
        "claude-code",
    ]))
    .unwrap();
    assert!(sess_csv.contains("sess-a"));
    assert!(!sess_csv.contains("sess-b"));

    // 5. mcp: get_usage_period honors since/until
    let mut mcp = Command::new(bin)
        .args(["mcp", "--offline", "--no-cost"])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn mcp");
    {
        let stdin = mcp.stdin.as_mut().unwrap();
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "get_usage_period",
                "arguments": {
                    "since": yesterday.to_string(),
                    "until": yesterday.to_string(),
                    "period": "daily"
                }
            }
        });
        writeln!(stdin, "{req}").unwrap();
    }
    let mcp_out = mcp.wait_with_output().unwrap();
    assert!(mcp_out.status.success());
    let mcp_resp: serde_json::Value =
        serde_json::from_slice(&mcp_out.stdout).expect("parse mcp response");
    let text = mcp_resp["result"]["content"][0]["text"].as_str().unwrap();
    let period_rep: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(period_rep["total_tokens"].as_u64(), Some(350));
}

#[test]
fn timezone_local_config_works_end_to_end() {
    use std::fs;
    use std::process::Command;
    use tempfile::TempDir;

    let dir = TempDir::new().unwrap();
    let home = dir.path();

    let cfg_dir = home.join(".config/tokemon");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config.toml"), "timezone = \"local\"\n").unwrap();

    let claude_dir = home.join(".claude/projects/tz-test");
    fs::create_dir_all(&claude_dir).unwrap();
    // 23:30 UTC on 2026-06-15 is 08:30 on 2026-06-16 in Asia/Tokyo (UTC+9).
    let line = serde_json::json!({
        "type": "assistant",
        "timestamp": "2026-06-15T23:30:00Z",
        "sessionId": "tz-sess",
        "message": {
            "id": "msg-tz-1",
            "model": "claude-sonnet-4-6",
            "usage": {
                "input_tokens": 100,
                "output_tokens": 50
            }
        }
    });
    fs::write(claude_dir.join("session.jsonl"), format!("{line}\n")).unwrap();

    let bin = env!("CARGO_BIN_EXE_tokemon");
    let mut cmd = Command::new(bin);
    cmd.args(["report", "--offline", "--no-cost", "--json"])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR");
    // Windows ignores POSIX TZ in chrono::Local (it reads the OS timezone).
    #[cfg(unix)]
    cmd.env("TZ", "Asia/Tokyo");
    let out = cmd
        .output()
        .expect("run tokemon report with local timezone");
    assert!(
        out.status.success(),
        "report failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rep: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let expected_date = if cfg!(unix) {
        "2026-06-16".to_string()
    } else {
        chrono::DateTime::parse_from_rfc3339("2026-06-15T23:30:00Z")
            .unwrap()
            .with_timezone(&chrono::Local)
            .date_naive()
            .to_string()
    };
    assert_eq!(
        rep["summaries"][0]["date"].as_str(),
        Some(expected_date.as_str())
    );
    assert_eq!(rep["total_tokens"].as_u64(), Some(150));

    // Also verify MCP honors timezone = "local" for get_usage_period and get_session_cost
    use std::io::Write;
    use std::process::Stdio;
    let mut mcp_cmd = Command::new(bin);
    mcp_cmd
        .args(["mcp", "--offline", "--no-cost"])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    #[cfg(unix)]
    mcp_cmd.env("TZ", "Asia/Tokyo");
    let mut mcp = mcp_cmd.spawn().expect("spawn mcp with local timezone");
    {
        let stdin = mcp.stdin.as_mut().unwrap();
        let req1 = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "get_usage_period",
                "arguments": {
                    "since": expected_date,
                    "until": expected_date,
                    "period": "daily"
                }
            }
        });
        let req2 = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "get_session_cost",
                "arguments": { "session_id": "session" }
            }
        });
        writeln!(stdin, "{req1}").unwrap();
        writeln!(stdin, "{req2}").unwrap();
    }
    let mcp_out = mcp.wait_with_output().unwrap();
    assert!(mcp_out.status.success());
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&mcp_out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid mcp json line"))
        .collect();
    assert_eq!(lines.len(), 2);

    let period_text = lines[0]["result"]["content"][0]["text"].as_str().unwrap();
    let period_rep: serde_json::Value = serde_json::from_str(period_text).unwrap();
    assert_eq!(period_rep["total_tokens"].as_u64(), Some(150));
    assert_eq!(
        period_rep["summaries"][0]["date"].as_str(),
        Some(expected_date.as_str())
    );

    let sess_text = lines[1]["result"]["content"][0]["text"].as_str().unwrap();
    let sess_rep: serde_json::Value = serde_json::from_str(sess_text).unwrap();
    assert_eq!(
        sess_rep["sessions"][0]["date"].as_str(),
        Some(expected_date.as_str())
    );
}

#[test]
fn test_cli_update_help_and_offline_guard() {
    let bin = env!("CARGO_BIN_EXE_tokemon");
    let help = std::process::Command::new(bin)
        .args(["update", "--help"])
        .output()
        .expect("run tokemon update --help");
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    for flag in [
        "--check",
        "--version",
        "--prerelease",
        "--force",
        "--allow-unverified",
    ] {
        assert!(help_text.contains(flag), "missing flag {flag} in help");
    }

    let tmp = tempfile::TempDir::new().unwrap();
    let offline = std::process::Command::new(bin)
        .args(["update", "--offline"])
        .env("TOKEMON_HOME", tmp.path())
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon update --offline");
    assert!(!offline.status.success());
    let stderr = String::from_utf8_lossy(&offline.stderr);
    assert!(
        stderr.contains("--offline"),
        "expected offline error in stderr, got: {stderr}"
    );
}

#[test]
fn test_cli_mcp_enhancements_end_to_end() {
    use std::fs;
    use std::io::Write;
    use std::process::{Command, Stdio};
    use tempfile::TempDir;

    let dir = TempDir::new().unwrap();
    let home = dir.path();
    let cfg_dir = home.join(".config/tokemon");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config.toml"), "[budget]\ndaily = 20.0\n").unwrap();

    let today = chrono::Utc::now().date_naive();
    let ts_today = format!("{today}T10:00:00Z");
    let claude_dir = home.join(".claude/projects/mcp-e2e");
    fs::create_dir_all(&claude_dir).unwrap();
    let rec1 = serde_json::json!({
        "type": "assistant",
        "timestamp": ts_today,
        "sessionId": "mcp-sess-1",
        "message": {
            "id": "msg-mcp-1",
            "model": "claude-sonnet-4-6",
            "usage": {
                "input_tokens": 300,
                "output_tokens": 120,
                "cache_read_input_tokens": 600
            }
        }
    });
    fs::write(claude_dir.join("mcp-sess-1.jsonl"), format!("{rec1}\n")).unwrap();

    let bin = env!("CARGO_BIN_EXE_tokemon");
    let cfg_out = Command::new(bin)
        .args(["mcp", "--json", "config", "--client", "codex"])
        .output()
        .expect("run tokemon mcp config");
    assert!(cfg_out.status.success());
    let cfg_json: serde_json::Value = serde_json::from_slice(&cfg_out.stdout).unwrap();
    assert_eq!(cfg_json["client"], "codex");
    assert!(cfg_json["snippet"]
        .as_str()
        .unwrap()
        .contains("[mcp_servers.tokemon]"));

    let mut mcp = Command::new(bin)
        .args(["mcp", "--offline", "--no-cost", "--watch-interval", "1"])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn mcp");

    {
        let stdin = mcp.stdin.as_mut().unwrap();
        let msgs = [
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/cancelled"}),
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"ping"}),
            serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_sessions","arguments":{}}}),
            serde_json::json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_model_breakdown","arguments":{"group_by":"model-client"}}}),
            serde_json::json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_burn_rate","arguments":{}}}),
            serde_json::json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"get_providers","arguments":{}}}),
            serde_json::json!({"jsonrpc":"2.0","id":7,"method":"resources/read","params":{"uri":"tokemon://budget/status"}}),
            serde_json::json!({"jsonrpc":"2.0","id":8,"method":"prompts/get","params":{"name":"budget_check","arguments":{}}}),
        ];
        for m in msgs {
            writeln!(stdin, "{m}").unwrap();
        }
    }

    let out = mcp.wait_with_output().unwrap();
    assert!(out.status.success());
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid mcp line"))
        .collect();
    assert_eq!(lines.len(), 8);
    assert_eq!(lines[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(lines[1]["result"], serde_json::json!({}));

    let sessions: serde_json::Value =
        serde_json::from_str(lines[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(sessions["total_matching_sessions"], 1);
    assert_eq!(sessions["sessions"][0]["session_id"], "mcp-sess-1");

    let models: serde_json::Value =
        serde_json::from_str(lines[3]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(models["total_tokens"], 1020);
    assert_eq!(models["models"][0]["cache_hit_pct"], 66.7);

    let burn: serde_json::Value =
        serde_json::from_str(lines[4]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(burn["window_minutes"], 60);

    let providers: serde_json::Value =
        serde_json::from_str(lines[5]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(providers["detected_count"].as_u64().unwrap() >= 1);

    let budget_res: serde_json::Value =
        serde_json::from_str(lines[6]["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(budget_res["daily"]["limit"], 20.0);

    let prompt_msg = lines[7]["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(prompt_msg.contains("Budget status JSON:"));
}

#[test]
fn test_cli_antigravity_custom_format_and_env_dirs() {
    use std::fs;
    use std::process::Command;

    fn varint(mut v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (v & 0x7F) as u8;
            v >>= 7;
            if v == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    }
    fn len_field(number: u64, payload: &[u8]) -> Vec<u8> {
        let mut out = varint(number << 3 | 2);
        out.extend(varint(payload.len() as u64));
        out.extend_from_slice(payload);
        out
    }
    fn gen_row(steps: &[u64], id: &str, display: Option<&str>) -> Vec<u8> {
        let mut meta = len_field(19, id.as_bytes());
        if let Some(disp) = display {
            meta.extend(len_field(21, disp.as_bytes()));
        }
        let packed: Vec<u8> = steps.iter().flat_map(|s| varint(*s)).collect();
        let mut blob = len_field(2, &packed);
        blob.extend(len_field(1, &meta));
        blob
    }

    let sandbox = tempfile::tempdir().expect("create temp sandbox");
    let home = sandbox.path();
    let custom_root = home.join("custom-agy");
    let custom_logs = custom_root.join("brain/c1/.system_generated/logs");
    fs::create_dir_all(&custom_logs).expect("create custom antigravity brain");

    fs::write(
        custom_logs.join("transcript.jsonl"),
        concat!(
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-04-02T10:00:00Z","input_tokens":10,"output_tokens":5}"#,
            "\n",
            r#"{"step_index":2,"type":"PLANNER_RESPONSE","created_at":"2026-04-02T10:01:00Z","input_tokens":20,"output_tokens":5}"#,
            "\n",
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","created_at":"2026-04-02T10:02:00Z","input_tokens":30,"output_tokens":5}"#,
            "\n",
            r#"{"step_index":4,"type":"PLANNER_RESPONSE","created_at":"2026-04-02T10:03:00Z","input_tokens":40,"output_tokens":5}"#,
            "\n",
            r#"{"step_index":5,"type":"PLANNER_RESPONSE","created_at":"2026-04-02T10:04:00Z","model":"route-x|gpt-5@default","input_tokens":50,"output_tokens":5}"#,
            "\n",
        ),
    )
    .expect("write transcript");

    let custom_conv = custom_root.join("conversations");
    fs::create_dir_all(&custom_conv).expect("create conversations dir");
    let db = rusqlite::Connection::open(custom_conv.join("c1.db")).expect("open c1.db");
    db.execute_batch("CREATE TABLE gen_metadata (idx integer, data blob, PRIMARY KEY (idx));")
        .expect("create gen_metadata");
    let long_id = format!(
        "alpha-v2|backend/region/checkpoints/{}/step_42",
        "segment-long/".repeat(10)
    );
    assert!(long_id.len() > 128);
    let rows = [
        gen_row(&[1], &long_id, Some("Alpha Pro")),
        gen_row(
            &[2],
            "route-3p|claude-sonnet-4-6@default",
            Some("Claude Sonnet 4.6"),
        ),
        gen_row(&[3], "MODEL_CUSTOM_SHARED", Some("Slot Model A")),
        gen_row(&[4], "MODEL_CUSTOM_SHARED", Some("Slot Model B")),
    ];
    for (idx, row) in rows.iter().enumerate() {
        db.execute(
            "INSERT INTO gen_metadata (idx, data) VALUES (?1, ?2)",
            rusqlite::params![idx as i64, row],
        )
        .expect("insert gen_metadata");
    }
    drop(db);

    let sources_dir = home.join(".config/tokemon/sources");
    fs::create_dir_all(&sources_dir).expect("create sources dir");
    let def_path = sources_dir.join("custom-agy.toml");
    fs::write(
        &def_path,
        "schema_version = 1\nname = \"custom-agy\"\ndisplay_name = \"Custom AGY\"\nformat = \"antigravity\"\nroots = [\"~/custom-agy/brain\"]\n",
    )
    .expect("write custom source definition");

    let bin = env!("CARGO_BIN_EXE_tokemon");
    let validate = Command::new(bin)
        .args(["source", "validate", def_path.to_str().unwrap()])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run source validate");
    assert!(
        validate.status.success(),
        "validate failed: {}",
        String::from_utf8_lossy(&validate.stderr)
    );
    let validate_out = String::from_utf8_lossy(&validate.stdout);
    assert!(validate_out.contains("Discovered files: 1"));
    assert!(validate_out.contains("Parsed records: 5"));

    let custom_report = Command::new(bin)
        .args([
            "report",
            "-p",
            "custom-agy",
            "--offline",
            "--json",
            "--no-cost",
        ])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .env_remove("TOKEMON_ANTIGRAVITY_DIRS")
        .output()
        .expect("run report for custom-agy");
    assert!(custom_report.status.success());
    let custom_json: serde_json::Value = serde_json::from_slice(&custom_report.stdout).unwrap();
    assert_eq!(custom_json["total_tokens"].as_u64(), Some(175));
    assert_eq!(
        custom_json["providers_found"],
        serde_json::json!(["custom-agy"])
    );
    let model_names: Vec<&str> = custom_json["summaries"][0]["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["model"].as_str())
        .collect();
    for expected in [
        "Alpha Pro",
        "claude-sonnet-4-6",
        "Slot Model A",
        "Slot Model B",
        "gpt-5",
    ] {
        assert!(
            model_names.contains(&expected),
            "missing model {expected} in {model_names:?}"
        );
    }

    // Also verify TOKEMON_ANTIGRAVITY_DIRS adds extra brain dirs under the built-in antigravity provider.
    let extra_brain = home.join("extra-agy/brain");
    let extra_logs = extra_brain.join("c2/.system_generated/logs");
    fs::create_dir_all(&extra_logs).expect("create extra brain");
    fs::write(
        extra_logs.join("transcript.jsonl"),
        r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-04-03T10:00:00Z","model":"gemini-4-hydrogen","input_tokens":75,"output_tokens":25}"#,
    )
    .expect("write extra transcript");

    let env_report = Command::new(bin)
        .args([
            "report",
            "-p",
            "antigravity",
            "--offline",
            "--json",
            "--no-cost",
        ])
        .env("TOKEMON_HOME", home)
        .env("TOKEMON_ANTIGRAVITY_DIRS", &extra_brain)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run report with TOKEMON_ANTIGRAVITY_DIRS");
    assert!(env_report.status.success());
    let env_json: serde_json::Value = serde_json::from_slice(&env_report.stdout).unwrap();
    assert_eq!(env_json["total_tokens"].as_u64(), Some(100));
    assert_eq!(
        env_json["providers_found"],
        serde_json::json!(["antigravity"])
    );
}

#[test]
fn test_cli_hermes_main_and_profile_databases() {
    use std::fs;
    use std::process::Command;

    let sandbox = tempfile::tempdir().expect("create temp sandbox");
    let home = sandbox.path();
    let hermes_dir = home.join(".hermes");
    let profile_dir = hermes_dir.join("profiles/work");
    fs::create_dir_all(&profile_dir).expect("create hermes profile dir");

    let main_conn = rusqlite::Connection::open(hermes_dir.join("state.db")).expect("open main db");
    main_conn
        .execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                source TEXT NOT NULL,
                model TEXT,
                started_at REAL NOT NULL,
                ended_at REAL,
                input_tokens INTEGER DEFAULT 0,
                output_tokens INTEGER DEFAULT 0,
                cache_read_tokens INTEGER DEFAULT 0,
                cache_write_tokens INTEGER DEFAULT 0,
                reasoning_tokens INTEGER DEFAULT 0,
                billing_provider TEXT,
                estimated_cost_usd REAL,
                actual_cost_usd REAL
            );
            INSERT INTO sessions VALUES (
                'h-main', 'cli', 'nvidia/nemotron-3-nano-30b-a3b:free',
                1774803402.02799, NULL, 1000, 200, 0, 0, 0, 'openrouter', 0.0, NULL
            );",
        )
        .expect("seed main hermes db");
    drop(main_conn);

    let work_conn = rusqlite::Connection::open(profile_dir.join("state.db")).expect("open work db");
    work_conn
        .execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                source TEXT NOT NULL,
                model TEXT,
                started_at REAL NOT NULL,
                ended_at REAL,
                input_tokens INTEGER DEFAULT 0,
                output_tokens INTEGER DEFAULT 0
            );
            CREATE TABLE session_model_usage (
                session_id TEXT,
                model TEXT,
                billing_provider TEXT,
                task TEXT,
                input_tokens INTEGER,
                output_tokens INTEGER,
                cache_read_tokens INTEGER,
                cache_write_tokens INTEGER,
                reasoning_tokens INTEGER,
                estimated_cost_usd REAL,
                actual_cost_usd REAL,
                first_seen REAL,
                last_seen REAL
            );
            INSERT INTO sessions VALUES ('h-work', 'cli', 'gpt-4o', 1774804000.0, NULL, 9999, 9999);
            INSERT INTO session_model_usage VALUES (
                'h-work', 'gpt-4o', 'openai', 'main', 300, 100, 50, 0, 0, NULL, NULL, 1774804000.0, 1774804050.0
            );",
        )
        .expect("seed work hermes db");
    drop(work_conn);

    let bin = env!("CARGO_BIN_EXE_tokemon");
    let out = Command::new(bin)
        .args(["report", "-p", "hermes", "--offline", "--json", "--no-cost"])
        .env("TOKEMON_HOME", home)
        .env_remove("HERMES_HOME")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon report -p hermes");
    assert!(
        out.status.success(),
        "hermes report failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("parse json");
    assert_eq!(report["providers_found"], serde_json::json!(["hermes"]));
    assert_eq!(report["total_tokens"].as_u64(), Some(1200 + 450));
}

#[test]
fn test_cli_muse_code_sessions_and_subagents() {
    use std::fs;
    use std::process::Command;

    let sandbox = tempfile::tempdir().expect("create temp sandbox");
    let home = sandbox.path();
    let main_dir = home.join(".local/share/muse/sessions/2026/12/07/muse-parent");
    let sub_dir = main_dir.join("subagent/muse-child");
    fs::create_dir_all(&sub_dir).expect("create muse session dirs");

    fs::write(
        main_dir.join("session.jsonl"),
        concat!(
            r#"{"sequence":1,"recorded_at":"2026-12-07T09:00:00Z","payload":{"run_id":"r1","event":{"kind":"model_completed","model":"muse-spark-1.3","response_id":"m1","usage":{"input_tokens":500,"output_tokens":120,"cache_read_tokens":300,"cache_write_tokens":50,"reasoning_tokens":80}}}}"#,
            "\n"
        ),
    )
    .expect("write parent muse session");
    fs::write(
        sub_dir.join("session.jsonl"),
        concat!(
            r#"{"sequence":1,"recorded_at":"2026-12-07T09:05:00Z","payload":{"run_id":"r2","event":{"kind":"model_completed","model":"muse-spark-1.3","response_id":"m2","usage":{"input_tokens":200,"output_tokens":40}}}}"#,
            "\n"
        ),
    )
    .expect("write child muse session");

    let bin = env!("CARGO_BIN_EXE_tokemon");
    let report_out = Command::new(bin)
        .args([
            "report",
            "-p",
            "muse-code",
            "--offline",
            "--json",
            "--no-cost",
        ])
        .env("TOKEMON_HOME", home)
        .env_remove("XDG_DATA_HOME")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon report -p muse-code");
    assert!(
        report_out.status.success(),
        "muse-code report failed: {}",
        String::from_utf8_lossy(&report_out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&report_out.stdout).expect("json");
    assert_eq!(report["providers_found"], serde_json::json!(["muse-code"]));
    // Parent: 500 + 50 + 120 = 670, Child: 200 + 40 = 240 => 910
    assert_eq!(report["total_tokens"].as_u64(), Some(910));

    let sess_out = Command::new(bin)
        .args([
            "sessions",
            "-p",
            "muse-code",
            "--offline",
            "--json",
            "--no-cost",
        ])
        .env("TOKEMON_HOME", home)
        .env_remove("XDG_DATA_HOME")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon sessions -p muse-code");
    assert!(sess_out.status.success());
    let sess_json: serde_json::Value = serde_json::from_slice(&sess_out.stdout).expect("json");
    let ids: Vec<&str> = sess_json["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["session_id"].as_str())
        .collect();
    assert!(ids.contains(&"muse-parent"));
    assert!(ids.contains(&"muse-child"));
}

#[test]
fn test_cli_discover_json_and_enhanced_source_paths() {
    use std::fs;
    use std::process::Command;

    let sandbox = tempfile::tempdir().expect("create temp sandbox");
    let home = sandbox.path();
    let claude_custom = home.join("custom-claude");
    let claude_proj = claude_custom.join("projects/demo");
    fs::create_dir_all(&claude_proj).expect("create custom claude project dir");
    fs::write(
        claude_proj.join("sess.jsonl"),
        concat!(
            r#"{"type":"assistant","timestamp":"2026-12-10T10:00:00Z","requestId":"r_ok","sessionId":"s1","message":{"id":"m_ok","model":"claude-opus-4-6","usage":{"input_tokens":100,"output_tokens":40,"cache_read_input_tokens":20,"cache_creation_input_tokens":300,"cache_creation":{"ephemeral_5m_input_tokens":100,"ephemeral_1h_input_tokens":200}}}}"#,
            "\n",
            r#"{"type":"assistant","isApiErrorMessage":true,"timestamp":"2026-12-10T10:01:00Z","requestId":"r_err","sessionId":"s1","message":{"id":"m_err","model":"claude-opus-4-6","usage":{"input_tokens":999,"output_tokens":999}}}"#,
            "\n"
        ),
    )
    .expect("write claude fixture");

    let codex_archived = home.join(".codex/archived_sessions");
    fs::create_dir_all(&codex_archived).expect("create codex archived_sessions");
    fs::write(
        codex_archived.join("rollout-2026-12-10T11-00-00-abc.jsonl"),
        concat!(
            r#"{"timestamp":"2026-12-10T11:00:00Z","type":"turn_context","payload":{"model":"gpt-5"}}"#,
            "\n",
            r#"{"timestamp":"2026-12-10T11:00:05Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":80,"output_tokens":20,"cached_input_tokens":0,"reasoning_output_tokens":0}}}}"#,
            "\n"
        ),
    )
    .expect("write codex fixture");

    let qwen_chats = home.join(".qwen/projects/proj-a/chats");
    fs::create_dir_all(&qwen_chats).expect("create qwen chats dir");
    fs::write(
        qwen_chats.join("chat-1.jsonl"),
        concat!(
            r#"{"uuid":"u1","timestamp":"2026-12-10T12:00:00Z","sessionId":"qs1","type":"assistant","model":"qwen3-coder-plus","usageMetadata":{"promptTokenCount":150,"candidatesTokenCount":50,"cachedContentTokenCount":30,"thoughtsTokenCount":10}}"#,
            "\n"
        ),
    )
    .expect("write qwen chat jsonl");

    let bin = env!("CARGO_BIN_EXE_tokemon");
    let discover_out = Command::new(bin)
        .args(["discover", "--json"])
        .env("TOKEMON_HOME", home)
        .env("CLAUDE_CONFIG_DIR", &claude_custom)
        .env_remove("CODEX_HOME")
        .env_remove("OPENCODE_DATA_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon discover --json");
    assert!(
        discover_out.status.success(),
        "discover --json failed: {}",
        String::from_utf8_lossy(&discover_out.stderr)
    );
    let discover_json: serde_json::Value =
        serde_json::from_slice(&discover_out.stdout).expect("parse discover json");
    let providers = discover_json["providers"]
        .as_array()
        .expect("providers array");
    assert!(discover_json["detected_count"].as_u64().unwrap_or(0) >= 3);
    for name in ["claude-code", "codex", "qwen"] {
        let found = providers
            .iter()
            .find(|p| p["name"] == name)
            .unwrap_or_else(|| panic!("missing provider {name} in discover json"));
        assert_eq!(found["available"], serde_json::json!(true), "{name}");
    }

    // Verify parsing counts only non-error Claude lines and includes Codex archived + Qwen JSONL.
    let report_out = Command::new(bin)
        .args(["report", "--offline", "--json", "--no-cost"])
        .env("TOKEMON_HOME", home)
        .env("CLAUDE_CONFIG_DIR", &claude_custom)
        .env_remove("CODEX_HOME")
        .env_remove("OPENCODE_DATA_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon report");
    assert!(report_out.status.success());
    let report_json: serde_json::Value =
        serde_json::from_slice(&report_out.stdout).expect("parse report json");
    // Claude non-error: 100 + 40 + 20 + 100(5m) + 200(1h) = 460
    // Codex archived: 80 + 20 = 100
    // Qwen JSONL: (150 - 30) + 50 + 30 + 10 = 210
    assert_eq!(report_json["total_tokens"].as_u64(), Some(460 + 100 + 210));
}

#[test]
fn test_cli_doctor_json_and_text() {
    use std::fs;
    use std::process::Command;

    let sandbox = tempfile::tempdir().expect("create temp sandbox");
    let home = sandbox.path();
    let claude_dir = home.join(".claude/projects/p1");
    fs::create_dir_all(&claude_dir).expect("create claude dir");
    fs::write(
        home.join(".claude/settings.json"),
        r#"{"cleanupPeriodDays": 30}"#,
    )
    .expect("write claude settings");
    fs::write(
        claude_dir.join("s.jsonl"),
        concat!(
            r#"{"type":"assistant","timestamp":"2026-12-10T10:00:00Z","requestId":"r1","sessionId":"s1","message":{"id":"m1","model":"totally-unpriced-custom-model","usage":{"input_tokens":100,"output_tokens":50}}}"#,
            "\n"
        ),
    )
    .expect("write claude jsonl");

    let bin = env!("CARGO_BIN_EXE_tokemon");
    let json_out = Command::new(bin)
        .args(["doctor", "--offline", "--json"])
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon doctor --json");
    assert!(
        json_out.status.success(),
        "doctor --json failed: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let doc: serde_json::Value =
        serde_json::from_slice(&json_out.stdout).expect("parse doctor json");
    assert_eq!(doc["claude_cleanup"]["ok"], serde_json::json!(false));
    assert_eq!(
        doc["claude_cleanup"]["cleanup_period_days"],
        serde_json::json!(30)
    );
    assert_eq!(doc["reconciliation"]["reconciled"], serde_json::json!(true));
    assert_eq!(
        doc["reconciliation"]["unpriced_requests"],
        serde_json::json!(1)
    );
    assert!(doc["pricing"]["unpriced_models"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "totally-unpriced-custom-model"));
    assert!(!doc["warnings"].as_array().unwrap().is_empty());

    let text_out = Command::new(bin)
        .args(["doctor", "--offline"])
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon doctor");
    assert!(text_out.status.success());
    let text = String::from_utf8_lossy(&text_out.stdout);
    assert!(text.contains("Reconciliation:"));
    assert!(text.contains("Claude Retention:"));
    assert!(text.contains("Warnings:"));
}

#[test]
fn test_cli_report_last_top_hide_zero_md_and_toon() {
    use chrono::{Duration, Utc};
    use std::fs;
    use std::process::Command;

    let sandbox = tempfile::tempdir().expect("create temp sandbox");
    let home = sandbox.path();
    let config_dir = home.join(".config/tokemon");
    fs::create_dir_all(&config_dir).expect("create config dir");
    fs::write(
        config_dir.join("pricing_override.json"),
        r#"{
            "model-a": {"input_cost_per_token": 0.005, "output_cost_per_token": 0.005},
            "model-b": {"input_cost_per_token": 0.001, "output_cost_per_token": 0.001},
            "model-zero": {"input_cost_per_token": 0.001, "output_cost_per_token": 0.001},
            "model-old": {"input_cost_per_token": 0.01, "output_cost_per_token": 0.01}
        }"#,
    )
    .expect("write pricing override");

    let claude_dir = home.join(".claude/projects/p1");
    fs::create_dir_all(&claude_dir).expect("create claude dir");

    let today = Utc::now();
    let yesterday = today - Duration::days(1);
    let old_day = today - Duration::days(30);

    let jsonl = format!(
        concat!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{t0}\",\"requestId\":\"r1\",\"sessionId\":\"s1\",\"message\":{{\"id\":\"m1\",\"model\":\"model-a\",\"usage\":{{\"input_tokens\":500,\"output_tokens\":200}}}}}}\n",
            "{{\"type\":\"assistant\",\"timestamp\":\"{t0}\",\"requestId\":\"r2\",\"sessionId\":\"s1\",\"message\":{{\"id\":\"m2\",\"model\":\"model-b\",\"usage\":{{\"input_tokens\":10,\"output_tokens\":5}}}}}}\n",
            "{{\"type\":\"assistant\",\"timestamp\":\"{t0}\",\"requestId\":\"r3\",\"sessionId\":\"s1\",\"message\":{{\"id\":\"m3\",\"model\":\"model-zero\",\"usage\":{{\"input_tokens\":0,\"output_tokens\":0}}}}}}\n",
            "{{\"type\":\"assistant\",\"timestamp\":\"{t1}\",\"requestId\":\"r4\",\"sessionId\":\"s1\",\"message\":{{\"id\":\"m4\",\"model\":\"model-a\",\"usage\":{{\"input_tokens\":100,\"output_tokens\":50}}}}}}\n",
            "{{\"type\":\"assistant\",\"timestamp\":\"{t2}\",\"requestId\":\"r5\",\"sessionId\":\"s1\",\"message\":{{\"id\":\"m5\",\"model\":\"model-old\",\"usage\":{{\"input_tokens\":9000,\"output_tokens\":9000}}}}}}\n"
        ),
        t0 = today.to_rfc3339(),
        t1 = yesterday.to_rfc3339(),
        t2 = old_day.to_rfc3339(),
    );
    fs::write(claude_dir.join("usage.jsonl"), jsonl).expect("write claude fixture");

    let bin = env!("CARGO_BIN_EXE_tokemon");
    let md_out = Command::new(bin)
        .args([
            "report",
            "--last",
            "7d",
            "-d",
            "breakdown",
            "--top",
            "1",
            "--hide-zero",
            "--md",
            "--offline",
        ])
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon report --md");
    assert!(
        md_out.status.success(),
        "report --md failed: {}",
        String::from_utf8_lossy(&md_out.stderr)
    );
    let md = String::from_utf8_lossy(&md_out.stdout);
    assert!(md.contains("| Date |"));
    assert!(md.contains("| :--- |"));
    assert!(md.contains("| **TOTAL** |"));
    assert!(md.contains("model-a"));
    assert!(!md.contains("model-b"));
    assert!(!md.contains("model-old"));
    assert!(!md.contains("model-zero"));

    let toon_out = Command::new(bin)
        .args([
            "report",
            "--last",
            "7d",
            "--top",
            "1",
            "--hide-zero",
            "--toon",
            "--offline",
        ])
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon report --toon");
    assert!(
        toon_out.status.success(),
        "report --toon failed: {}",
        String::from_utf8_lossy(&toon_out.stderr)
    );
    let toon = String::from_utf8_lossy(&toon_out.stdout);
    assert!(toon.contains("period: daily"));
    assert!(toon.contains("summaries[1]"));
    assert!(!toon.contains("model-old"));
    assert!(!toon.contains("model-zero"));
}

#[test]
fn test_cli_status_format_exit_code_and_write_state() {
    use chrono::Utc;
    use std::fs;
    use std::process::Command;

    let empty_sandbox = tempfile::tempdir().expect("create empty sandbox");
    let bin = env!("CARGO_BIN_EXE_tokemon");

    // 1. Empty workspace with --exit-code returns 20
    let empty_out = Command::new(bin)
        .args(["status", "--exit-code", "--offline"])
        .env("TOKEMON_HOME", empty_sandbox.path())
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run empty tokemon status");
    assert_eq!(empty_out.status.code(), Some(20));

    // Seed today's usage with 600 input + 400 output @ $0.01/tok = $10.00
    let sandbox = tempfile::tempdir().expect("create seeded sandbox");
    let home = sandbox.path();
    let config_dir = home.join(".config/tokemon");
    fs::create_dir_all(&config_dir).expect("create config dir");
    fs::write(
        config_dir.join("pricing_override.json"),
        r#"{"claude-opus-4-6": {"input_cost_per_token": 0.01, "output_cost_per_token": 0.01}}"#,
    )
    .expect("write pricing override");

    let claude_dir = home.join(".claude/projects/p1");
    fs::create_dir_all(&claude_dir).expect("create claude dir");
    fs::write(
        claude_dir.join("today.jsonl"),
        format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"requestId\":\"r1\",\"sessionId\":\"s1\",\"message\":{{\"id\":\"m1\",\"model\":\"claude-opus-4-6\",\"usage\":{{\"input_tokens\":600,\"output_tokens\":400}}}}}}\n",
            ts = Utc::now().to_rfc3339()
        ),
    )
    .expect("write today usage");

    let state_path = home.join("state/status.json");

    // 2. Budget 10.0 => 100% => exit 11, verify --format and --write-state
    fs::write(config_dir.join("config.toml"), "[budget]\ndaily = 10.0\n").expect("write budget=10");
    let over_out = Command::new(bin)
        .args([
            "status",
            "--offline",
            "--exit-code",
            "--format",
            "{cost}|{tokens}|{providers}|{period}|{budget}|{burn}",
            "--write-state",
            state_path.to_str().unwrap(),
        ])
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run over-budget status");
    assert_eq!(over_out.status.code(), Some(11));
    let formatted = String::from_utf8_lossy(&over_out.stdout);
    assert!(
        formatted.contains("$10.00|1.0K|1 provider|today|"),
        "unexpected formatted output: {formatted}"
    );
    assert!(
        formatted.contains("OVER $10 limit"),
        "formatted: {formatted}"
    );
    assert!(state_path.is_file(), "status state file must exist");
    let state_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_path).expect("read state"))
            .expect("parse state json");
    assert_eq!(state_json["schema_version"], serde_json::json!(1));
    assert_eq!(state_json["total_tokens"], serde_json::json!(1000));

    // 3. Budget 12.0 => ~83% => exit 10
    fs::write(config_dir.join("config.toml"), "[budget]\ndaily = 12.0\n").expect("write budget=12");
    let warn_out = Command::new(bin)
        .args(["status", "--offline", "--exit-code"])
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run near-budget status");
    assert_eq!(warn_out.status.code(), Some(10));

    // 4. Budget 100.0 => 10% => exit 0
    fs::write(config_dir.join("config.toml"), "[budget]\ndaily = 100.0\n")
        .expect("write budget=100");
    let ok_out = Command::new(bin)
        .args(["status", "--offline", "--exit-code"])
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run ok-budget status");
    assert_eq!(ok_out.status.code(), Some(0));

    // 5. Budget command prints Daily period with pace status
    let budget_out = Command::new(bin)
        .args(["budget", "--offline"])
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon budget");
    assert!(budget_out.status.success());
    let budget_text = String::from_utf8_lossy(&budget_out.stdout);
    assert!(budget_text.contains("Daily:"), "budget text: {budget_text}");
    assert!(budget_text.contains("proj "), "budget text: {budget_text}");

    // 6. Status --json --exit-code --since/--until still exits 11 on breached budget even when scoped slice is empty
    let tomorrow = (chrono::Utc::now().date_naive() + chrono::Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    fs::write(config_dir.join("config.toml"), "[budget]\ndaily = 10.0\n").expect("write budget=10");
    let json_exit_out = Command::new(bin)
        .args([
            "status",
            "--json",
            "--offline",
            "--exit-code",
            "--since",
            &tomorrow,
            "--until",
            &tomorrow,
        ])
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run status --json --exit-code with empty display slice");
    assert_eq!(json_exit_out.status.code(), Some(11));
    let json_val: serde_json::Value =
        serde_json::from_slice(&json_exit_out.stdout).expect("parse status json");
    assert_eq!(json_val["state"], "empty");

    // 7. Report --no-cost --json and --toon emit 0 / omit unpriced_requests
    let no_cost_json_out = Command::new(bin)
        .args(["report", "--no-cost", "--offline", "--json"])
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run report --no-cost --json");
    assert!(no_cost_json_out.status.success());
    let nc_json_str = String::from_utf8_lossy(&no_cost_json_out.stdout);
    assert!(
        !nc_json_str.contains("unpriced_requests"),
        "no-cost JSON should omit unpriced_requests: {nc_json_str}"
    );

    let no_cost_toon_out = Command::new(bin)
        .args(["report", "--no-cost", "--offline", "--toon"])
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run report --no-cost --toon");
    assert!(no_cost_toon_out.status.success());
    let nc_toon_str = String::from_utf8_lossy(&no_cost_toon_out.stdout);
    assert!(
        !nc_toon_str.contains("unpriced_requests"),
        "no-cost TOON should omit unpriced_requests: {nc_toon_str}"
    );
    assert!(
        !nc_toon_str.contains('—'),
        "no-cost TOON should not render unpriced em-dash: {nc_toon_str}"
    );
}

#[test]
fn test_cli_tray_once_and_waybar() {
    use std::fs;
    use std::process::Command;

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let claude_dir = home.join(".claude").join("projects").join("proj-tray");
    fs::create_dir_all(&claude_dir).expect("create claude dir");
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let line = format!(
        r#"{{"type":"assistant","timestamp":"{today}T12:00:00Z","sessionId":"tray-sess-1","message":{{"id":"msg-tray-1","model":"claude-sonnet-4-6","usage":{{"input_tokens":5000,"output_tokens":1500,"cache_read_input_tokens":2000,"cache_creation_input_tokens":500}}}}}}"#
    );
    fs::write(claude_dir.join("session.jsonl"), format!("{line}\n")).expect("write fixture");

    let bin = env!("CARGO_BIN_EXE_tokemon");

    let once_out = Command::new(bin)
        .args(["tray", "--once", "--offline", "--no-cost"])
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon tray --once");
    assert!(
        once_out.status.success(),
        "tray --once stderr: {}",
        String::from_utf8_lossy(&once_out.stderr)
    );
    let once_str = String::from_utf8_lossy(&once_out.stdout);
    assert!(once_str.contains("Tokemon · Today"), "{once_str}");
    assert!(once_str.contains("9.0K tok"), "{once_str}");
    assert!(once_str.contains("Top Models:"), "{once_str}");

    let waybar_out = Command::new(bin)
        .args(["tray", "--waybar", "--offline", "--no-cost"])
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon tray --waybar");
    assert!(
        waybar_out.status.success(),
        "tray --waybar stderr: {}",
        String::from_utf8_lossy(&waybar_out.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&waybar_out.stdout).expect("valid waybar JSON");
    assert_eq!(parsed["text"], "9.0K tok");
    assert_eq!(parsed["class"], "normal");
    assert!(parsed["tooltip"]
        .as_str()
        .unwrap_or("")
        .contains("Tokemon · Today"));
}

#[test]
fn test_cli_completions_config_and_archive_roundtrip_in_sandbox() {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    let bin = env!("CARGO_BIN_EXE_tokemon");
    let comp = Command::new(bin)
        .args(["completions", "bash"])
        .output()
        .expect("run tokemon completions bash");
    assert!(
        comp.status.success(),
        "completions stderr: {}",
        String::from_utf8_lossy(&comp.stderr)
    );
    let comp_str = String::from_utf8_lossy(&comp.stdout);
    assert!(comp_str.contains("tokemon"), "{comp_str}");

    let tmp_export = tempfile::tempdir().expect("tempdir export");
    let home_export = tmp_export.path();
    let run_in = |home: &Path, args: &[&str]| {
        Command::new(bin)
            .args(args)
            .env("TOKEMON_HOME", home)
            .env_remove("TOKEMON_CONFIG_DIR")
            .env_remove("TOKEMON_CACHE_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_CACHE_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .output()
            .expect("run tokemon")
    };

    let set_tz = run_in(
        home_export,
        &["config", "set", "timezone", "America/New_York"],
    );
    assert!(
        set_tz.status.success(),
        "config set timezone stderr: {}",
        String::from_utf8_lossy(&set_tz.stderr)
    );
    let get_tz = run_in(home_export, &["config", "get", "timezone"]);
    assert!(get_tz.status.success());
    assert_eq!(
        String::from_utf8_lossy(&get_tz.stdout).trim(),
        "America/New_York"
    );

    let set_wd = run_in(
        home_export,
        &["config", "set", "budget.workdays_only", "true"],
    );
    assert!(set_wd.status.success());

    let list_json = run_in(home_export, &["--json", "config", "list"]);
    assert!(list_json.status.success());
    let list_val: serde_json::Value =
        serde_json::from_slice(&list_json.stdout).expect("valid config list JSON");
    assert_eq!(list_val["timezone"], "America/New_York");
    assert_eq!(list_val["budget.workdays_only"], "true");

    let cfg_path_out = run_in(home_export, &["config", "path"]);
    assert!(cfg_path_out.status.success());
    let cfg_path_str = String::from_utf8_lossy(&cfg_path_out.stdout)
        .trim()
        .to_string();
    assert!(
        Path::new(&cfg_path_str).is_file(),
        "missing config file at {cfg_path_str}"
    );

    let claude_dir = home_export
        .join(".claude")
        .join("projects")
        .join("proj-arc");
    fs::create_dir_all(&claude_dir).expect("create claude dir");
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let line = format!(
        r#"{{"type":"assistant","timestamp":"{today}T12:00:00Z","sessionId":"arc-sess-1","message":{{"id":"msg-arc-1","model":"claude-sonnet-4-6","usage":{{"input_tokens":1000,"output_tokens":200}}}}}}"#
    );
    fs::write(claude_dir.join("session.jsonl"), format!("{line}\n")).expect("write fixture");

    let archive_path = home_export.join("backup.tokemon.json");
    let archive_arg = archive_path.to_str().expect("utf8 archive path");
    let export_out = run_in(
        home_export,
        &["export", archive_arg, "--offline", "--no-cost"],
    );
    assert!(
        export_out.status.success(),
        "export stderr: {}",
        String::from_utf8_lossy(&export_out.stderr)
    );
    assert!(archive_path.is_file());

    let tmp_import = tempfile::tempdir().expect("tempdir import");
    let home_import = tmp_import.path();
    let dry_before = run_in(
        home_import,
        &["--json", "import", archive_arg, "--dry-run", "--offline"],
    );
    assert!(
        dry_before.status.success(),
        "dry-run import stderr: {}",
        String::from_utf8_lossy(&dry_before.stderr)
    );
    let dry_before_val: serde_json::Value =
        serde_json::from_slice(&dry_before.stdout).expect("dry-run JSON");
    assert_eq!(dry_before_val["dry_run"], true);
    assert_eq!(dry_before_val["imported"], 1);
    assert_eq!(dry_before_val["skipped_duplicates"], 0);
    assert!(
        !home_import
            .join(".cache")
            .join("tokemon")
            .join("usage.db")
            .exists(),
        "dry-run should not create usage.db"
    );

    let import_out = run_in(home_import, &["--json", "import", archive_arg, "--offline"]);
    assert!(
        import_out.status.success(),
        "import stderr: {}",
        String::from_utf8_lossy(&import_out.stderr)
    );
    let import_val: serde_json::Value =
        serde_json::from_slice(&import_out.stdout).expect("import JSON");
    assert_eq!(import_val["dry_run"], false);
    assert_eq!(import_val["imported"], 1);
    assert_eq!(import_val["skipped_duplicates"], 0);

    let dry_after = run_in(
        home_import,
        &["--json", "import", archive_arg, "--dry-run", "--offline"],
    );
    assert!(dry_after.status.success());
    let dry_after_val: serde_json::Value =
        serde_json::from_slice(&dry_after.stdout).expect("dry-run after JSON");
    assert_eq!(dry_after_val["imported"], 0);
    assert_eq!(dry_after_val["skipped_duplicates"], 1);
}

fn run_in_sandbox(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_tokemon"))
        .args(args)
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .output()
        .expect("run tokemon")
}

fn assert_machine_outputs_stay_usd(home: &std::path::Path) {
    let report_json = run_in_sandbox(
        home,
        &[
            "report",
            "--offline",
            "--json",
            "--currency",
            "EUR",
            "--fx-rate",
            "0.9",
        ],
    );
    assert!(report_json.status.success());
    assert!(!String::from_utf8_lossy(&report_json.stdout).contains('€'));
    let report_val: serde_json::Value =
        serde_json::from_slice(&report_json.stdout).expect("report JSON");
    assert_eq!(report_val["total_cost"], serde_json::json!(10.0));

    let status_json = run_in_sandbox(
        home,
        &[
            "status",
            "--offline",
            "--json",
            "--currency",
            "EUR",
            "--fx-rate",
            "0.9",
        ],
    );
    assert!(status_json.status.success());
    let status_val: serde_json::Value =
        serde_json::from_slice(&status_json.stdout).expect("status JSON");
    assert_eq!(status_val["schema_version"], serde_json::json!(1));
    assert_eq!(status_val["total_cost"], serde_json::json!(10.0));

    let report_csv = run_in_sandbox(
        home,
        &[
            "report",
            "--offline",
            "--csv",
            "--currency",
            "EUR",
            "--fx-rate",
            "0.9",
        ],
    );
    assert!(report_csv.status.success());
    let csv_str = String::from_utf8_lossy(&report_csv.stdout);
    assert!(csv_str.contains(",10.00"), "{csv_str}");
    assert!(!csv_str.contains('€'));

    let report_toon = run_in_sandbox(
        home,
        &[
            "report",
            "--offline",
            "--toon",
            "--currency",
            "EUR",
            "--fx-rate",
            "0.9",
        ],
    );
    assert!(report_toon.status.success());
    let toon_str = String::from_utf8_lossy(&report_toon.stdout);
    assert!(toon_str.contains("total_cost: 10.0000"), "{toon_str}");
    assert!(!toon_str.contains('€'));
}

#[test]
fn test_cli_currency_display_and_usd_canonical_machine_outputs() {
    use chrono::Utc;
    use std::fs;

    let sandbox = tempfile::tempdir().expect("create temp sandbox");
    let home = sandbox.path();
    let cfg_dir = home.join(".config/tokemon");
    fs::create_dir_all(&cfg_dir).expect("create config dir");
    fs::write(
        cfg_dir.join("pricing_override.json"),
        r#"{"claude-opus-4-6": {"input_cost_per_token": 0.01, "output_cost_per_token": 0.01}}"#,
    )
    .expect("write pricing override");
    fs::write(cfg_dir.join("config.toml"), "[budget]\ndaily = 10.0\n").expect("write config.toml");

    let claude_dir = home.join(".claude/projects/demo");
    fs::create_dir_all(&claude_dir).expect("create claude dir");
    let ts = (Utc::now() - chrono::Duration::minutes(2)).to_rfc3339();
    fs::write(
        claude_dir.join("today.jsonl"),
        format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"r1","sessionId":"s1","message":{{"id":"m1","model":"claude-opus-4-6","usage":{{"input_tokens":600,"output_tokens":400}}}}}}"#
        ) + "\n",
    )
    .expect("write usage");

    let report_eur = run_in_sandbox(
        home,
        &[
            "report",
            "--offline",
            "--currency",
            "EUR",
            "--fx-rate",
            "0.9",
        ],
    );
    assert!(
        report_eur.status.success(),
        "report EUR stderr: {}",
        String::from_utf8_lossy(&report_eur.stderr)
    );
    let report_eur_str = String::from_utf8_lossy(&report_eur.stdout);
    assert!(report_eur_str.contains("€9.00"), "{report_eur_str}");
    assert!(!report_eur_str.contains('$'), "{report_eur_str}");

    let status_eur = run_in_sandbox(
        home,
        &[
            "status",
            "--offline",
            "--currency",
            "EUR",
            "--fx-rate",
            "0.9",
            "--burn-rate",
            "--format",
            "{cost}|{budget}|{burn}",
        ],
    );
    assert!(status_eur.status.success());
    let status_eur_str = String::from_utf8_lossy(&status_eur.stdout);
    assert!(
        status_eur_str.contains("€9.00|OVER €9 limit|"),
        "{status_eur_str}"
    );
    assert!(status_eur_str.contains("€108.00/hr"), "{status_eur_str}");
    assert!(!status_eur_str.contains('$'), "{status_eur_str}");

    let budget_jpy = run_in_sandbox(
        home,
        &[
            "budget",
            "--offline",
            "--currency",
            "JPY",
            "--fx-rate",
            "150",
        ],
    );
    assert!(budget_jpy.status.success());
    assert!(String::from_utf8_lossy(&budget_jpy.stdout).contains("¥1500"));

    assert_machine_outputs_stay_usd(home);

    assert!(
        run_in_sandbox(home, &["config", "set", "display_currency", "EUR"])
            .status
            .success()
    );
    assert!(run_in_sandbox(home, &["config", "set", "fx_rate", "0.85"])
        .status
        .success());
    let from_cfg = run_in_sandbox(home, &["report", "--offline"]);
    assert!(from_cfg.status.success());
    assert!(String::from_utf8_lossy(&from_cfg.stdout).contains("€8.50"));

    assert_mcp_stays_usd(home);
}

fn assert_mcp_stays_usd(home: &std::path::Path) {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    let mut child = Command::new(env!("CARGO_BIN_EXE_tokemon"))
        .args([
            "mcp",
            "--no-watch",
            "--offline",
            "--currency",
            "EUR",
            "--fx-rate",
            "0.85",
        ])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn tokemon mcp");

    let mut stdin = child.stdin.take().expect("mcp stdin");
    let mut reader = BufReader::new(child.stdout.take().expect("mcp stdout"));
    let reqs = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_burn_rate","arguments":{"window_minutes":60}}}"#,
        "\n"
    );
    stdin.write_all(reqs.as_bytes()).unwrap();
    drop(stdin);

    let mut line = String::new();
    let mut found_burn = false;
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        if let Ok(resp) = serde_json::from_str::<serde_json::Value>(&line) {
            if resp.get("id") == Some(&serde_json::json!(2)) {
                let text = resp["result"]["content"][0]["text"].as_str().unwrap_or("");
                let parsed: serde_json::Value = serde_json::from_str(text).unwrap();
                let formatted = parsed["formatted"].as_str().unwrap_or("");
                assert!(
                    formatted.contains('$'),
                    "MCP burn rate must stay USD: {formatted}"
                );
                assert!(
                    !formatted.contains('€'),
                    "MCP burn rate leaked EUR: {formatted}"
                );
                found_burn = true;
            }
        }
        line.clear();
    }
    let _ = child.wait();
    assert!(found_burn, "missing MCP get_burn_rate response");
}

fn seed_tail_sandbox(home: &std::path::Path) -> std::path::PathBuf {
    use std::fs;

    let cfg_dir = home.join(".config/tokemon");
    fs::create_dir_all(&cfg_dir).expect("create config dir");
    fs::write(
        cfg_dir.join("pricing_override.json"),
        concat!(
            r#"{"claude-opus-4-6": {"input_cost_per_token": 0.01, "output_cost_per_token": 0.01},"#,
            r#""claude-sonnet-4-6": {"input_cost_per_token": 0.001, "output_cost_per_token": 0.001},"#,
            r#""gpt-5-codex": {"input_cost_per_token": 0.002, "output_cost_per_token": 0.002}}"#
        ),
    )
    .expect("write pricing override");

    let claude_dir = home.join(".claude/projects/demo");
    fs::create_dir_all(&claude_dir).expect("create claude dir");
    let claude_log = claude_dir.join("sess-alpha.jsonl");
    fs::write(
        &claude_log,
        concat!(
            r#"{"type":"assistant","timestamp":"2026-04-01T10:00:00Z","requestId":"r1","sessionId":"sess-alpha","message":{"id":"m1","model":"claude-opus-4-6","usage":{"input_tokens":100,"output_tokens":50}}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-04-01T10:05:00Z","requestId":"r2","sessionId":"sess-alpha","message":{"id":"m2","model":"claude-sonnet-4-6","usage":{"input_tokens":200,"output_tokens":100}}}"#,
            "\n"
        ),
    )
    .expect("write claude log");

    let codex_dir = home.join(".codex/sessions/2026/04/01");
    fs::create_dir_all(&codex_dir).expect("create codex dir");
    fs::write(
        codex_dir.join("rollout-1.jsonl"),
        concat!(
            r#"{"type":"turn_context","timestamp":"2026-04-01T10:10:00Z","payload":{"model":"gpt-5-codex"}}"#,
            "\n",
            r#"{"type":"event_msg","timestamp":"2026-04-01T10:10:01Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":500,"output_tokens":250,"cached_input_tokens":0}}}}"#,
            "\n"
        ),
    )
    .expect("write codex log");

    claude_log
}

#[test]
fn test_cli_tail_once_formats_and_filters() {
    let sandbox = tempfile::tempdir().expect("create temp sandbox");
    let home = sandbox.path();
    let _claude_log = seed_tail_sandbox(home);

    let pretty = run_in_sandbox(
        home,
        &[
            "tail",
            "--once",
            "--offline",
            "--last",
            "2",
            "--currency",
            "EUR",
            "--fx-rate",
            "0.9",
        ],
    );
    assert!(
        pretty.status.success(),
        "tail pretty stderr: {}",
        String::from_utf8_lossy(&pretty.stderr)
    );
    let pretty_str = String::from_utf8_lossy(&pretty.stdout);
    let pretty_lines: Vec<&str> = pretty_str.lines().collect();
    assert_eq!(pretty_lines.len(), 2, "{pretty_str}");
    assert!(pretty_lines[0].contains("Claude Code"), "{pretty_str}");
    assert!(pretty_lines[0].contains("€0.27"), "{pretty_str}");
    assert!(pretty_lines[1].contains("Codex CLI"), "{pretty_str}");
    assert!(pretty_lines[1].contains("€1.35"), "{pretty_str}");

    let filtered = run_in_sandbox(
        home,
        &[
            "tail",
            "--once",
            "--offline",
            "-p",
            "claude-code",
            "--model",
            "opus",
            "--format",
            "compact",
            "--no-cost",
        ],
    );
    assert!(filtered.status.success());
    let filtered_str = String::from_utf8_lossy(&filtered.stdout);
    let filtered_lines: Vec<&str> = filtered_str.lines().collect();
    assert_eq!(filtered_lines.len(), 1, "{filtered_str}");
    assert!(filtered_lines[0].contains("opus-4-6"), "{filtered_str}");
    assert!(!filtered_lines[0].contains('$'), "{filtered_str}");
    assert!(!filtered_lines[0].contains('€'), "{filtered_str}");

    let json_once = run_in_sandbox(
        home,
        &[
            "tail",
            "--once",
            "--offline",
            "--format",
            "json",
            "--currency",
            "EUR",
            "--fx-rate",
            "0.9",
        ],
    );
    assert!(json_once.status.success());
    let json_val: serde_json::Value = serde_json::from_slice(&json_once.stdout).expect("tail json");
    assert_eq!(json_val["count"], serde_json::json!(3));
    assert_eq!(json_val["turns"][0]["cost_usd"], serde_json::json!(1.5));
    assert!(!String::from_utf8_lossy(&json_once.stdout).contains('€'));

    let empty_once = run_in_sandbox(home, &["tail", "--once", "--offline", "--no-backlog"]);
    assert!(empty_once.status.success());
    assert!(empty_once.stdout.is_empty());
}

#[test]
fn test_cli_tail_live_stream_emits_new_turn_and_delta() {
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    let sandbox = tempfile::tempdir().expect("create temp sandbox");
    let home = sandbox.path();
    let claude_log = seed_tail_sandbox(home);

    let mut child = Command::new(env!("CARGO_BIN_EXE_tokemon"))
        .args([
            "tail",
            "--offline",
            "--no-backlog",
            "--interval",
            "100",
            "--format",
            "ndjson",
            "-p",
            "claude-code",
        ])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn live tokemon tail");

    let stdout = child.stdout.take().expect("tail child stdout");
    let (line_tx, line_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });

    std::thread::sleep(std::time::Duration::from_millis(250));

    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&claude_log)
        .expect("open claude log for append");
    writeln!(
        file,
        r#"{{"type":"assistant","timestamp":"2026-04-01T10:15:00Z","requestId":"r3","sessionId":"sess-alpha","message":{{"id":"m3","model":"claude-opus-4-6","usage":{{"input_tokens":100,"output_tokens":20}}}}}}"#
    )
    .expect("append initial live chunk");
    file.flush().unwrap();

    let first_line = line_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("receive live turn event");
    let ev1: serde_json::Value = serde_json::from_str(&first_line).expect("parse turn ndjson");
    assert_eq!(ev1["event"], "turn");
    assert_eq!(ev1["output_tokens"], 20);

    writeln!(
        file,
        r#"{{"type":"assistant","timestamp":"2026-04-01T10:15:02Z","requestId":"r3","sessionId":"sess-alpha","message":{{"id":"m3","model":"claude-opus-4-6","usage":{{"input_tokens":100,"output_tokens":95}}}}}}"#
    )
    .expect("append streaming delta chunk");
    file.flush().unwrap();

    let second_line = line_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("receive live delta event");
    let ev2: serde_json::Value = serde_json::from_str(&second_line).expect("parse delta ndjson");
    assert_eq!(ev2["event"], "delta");
    assert_eq!(ev2["output_tokens"], 95);
    assert_eq!(ev2["delta_output_tokens"], 75);

    let _ = child.kill();
    let _ = child.wait();
}

fn seed_estimate_sandbox(home: &std::path::Path) -> std::path::PathBuf {
    use std::fs;

    let cache_dir = home.join(".cache/tokemon");
    let project = home.join("project");
    fs::create_dir_all(&cache_dir).expect("create cache dir");
    fs::create_dir_all(project.join("src")).expect("create src dir");
    fs::create_dir_all(project.join("target/debug")).expect("create target dir");

    fs::write(
        cache_dir.join("pricing.json"),
        r#"{
            "claude-sonnet-4-6": {
                "input_cost_per_token": 0.000003,
                "output_cost_per_token": 0.000015,
                "cache_read_input_token_cost": 0.0000003,
                "input_cost_per_token_above_200k_tokens": 0.000006,
                "output_cost_per_token_above_200k_tokens": 0.0000225,
                "cache_read_input_token_cost_above_200k_tokens": 0.0000006
            }
        }"#,
    )
    .expect("write pricing catalog");

    fs::write(
        project.join("CLAUDE.md"),
        "Always keep code clean and add unit tests.\n",
    )
    .expect("write CLAUDE.md");
    fs::write(
        project.join("src/lib.rs"),
        "pub fn greet(name: &str) -> String { format!(\"hello {name}\") }\n",
    )
    .expect("write lib.rs");
    fs::write(
        project.join("target/debug/ignored.rs"),
        "ignored artifact\n",
    )
    .expect("write ignored target file");
    fs::write(
        project.join("logo.png"),
        [0x89_u8, b'P', b'N', b'G', 0x00, 0x01, 0x02],
    )
    .expect("write binary fixture");

    project
}

fn run_estimate_in(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_tokemon"))
        .args(args)
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run tokemon estimate")
}

#[test]
fn test_cli_estimate_scans_files_prompt_and_stdin_in_sandbox() {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let sandbox = tempfile::tempdir().expect("tempdir");
    let home = sandbox.path();
    let project = seed_estimate_sandbox(home);
    let project_arg = project.to_str().expect("utf8 path");

    let est_json_out = run_estimate_in(
        home,
        &[
            "estimate",
            project_arg,
            "--prompt",
            "Explain greet()",
            "--model",
            "claude-sonnet-4-6",
            "--turns",
            "2",
            "--output-tokens",
            "400",
            "--cached-ratio",
            "0.8",
            "--offline",
            "--format",
            "json",
        ],
    );
    assert!(est_json_out.status.success());
    let est_val: serde_json::Value =
        serde_json::from_slice(&est_json_out.stdout).expect("parse estimate JSON");
    assert_eq!(est_val["schema_version"], 1);
    assert_eq!(est_val["pricing_status"], "catalog_priced");
    assert_eq!(est_val["inputs"]["scanned_files"], 1);
    assert_eq!(est_val["inputs"]["skipped_binary_files"], 1);
    assert_eq!(
        est_val["inputs"]["instruction_files"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(est_val["inputs"]["instruction_tokens"].as_u64().unwrap() > 0);
    assert!(est_val["cost"]["estimated_cost_usd"].as_f64().unwrap() > 0.0);
    assert_eq!(est_val["tariff_cliff"]["peak_turn_crosses"], false);

    let est_md_out = run_estimate_in(
        home,
        &[
            "estimate",
            project_arg,
            "--model",
            "claude-sonnet-4-6",
            "--no-instructions",
            "--offline",
            "--format",
            "markdown",
        ],
    );
    assert!(est_md_out.status.success());
    let md_str = String::from_utf8_lossy(&est_md_out.stdout);
    assert!(
        md_str.contains("## Preflight Token & Cost Estimate"),
        "{md_str}"
    );
    assert!(md_str.contains("| Instruction files (0) | 0 |"), "{md_str}");

    let mut child = Command::new(env!("CARGO_BIN_EXE_tokemon"))
        .args([
            "estimate",
            "-",
            "--model",
            "claude-sonnet-4-6",
            "--no-instructions",
            "--offline",
            "--format",
            "table",
        ])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn estimate stdin");
    child
        .stdin
        .as_mut()
        .expect("piped stdin")
        .write_all(b"Summarize this payload from stdin.")
        .expect("write stdin");
    let stdin_out = child.wait_with_output().expect("wait estimate stdin");
    assert!(stdin_out.status.success());
    let stdin_table = String::from_utf8_lossy(&stdin_out.stdout);
    assert!(stdin_table.contains("TOTAL"), "{stdin_table}");
    assert!(stdin_table.contains("Tier-1 rates:"), "{stdin_table}");
}

#[test]
fn test_cli_estimate_200k_cliff_and_unpriced_model_in_sandbox() {
    use std::fs;
    use std::process::Command;

    let sandbox = tempfile::tempdir().expect("tempdir");
    let home = sandbox.path();
    let _ = seed_estimate_sandbox(home);
    let bin = env!("CARGO_BIN_EXE_tokemon");

    let big_file = home.join("big_context.txt");
    let big_text = "word ".repeat(210_000);
    fs::write(&big_file, big_text).expect("write big_context.txt");
    let cliff_out = Command::new(bin)
        .args([
            "estimate",
            big_file.to_str().expect("utf8 path"),
            "--model",
            "claude-sonnet-4-6",
            "--turns",
            "2",
            "--output-tokens",
            "2000",
            "--no-instructions",
            "--offline",
            "--json",
        ])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run estimate 200k cliff");
    assert!(cliff_out.status.success());
    let cliff_val: serde_json::Value =
        serde_json::from_slice(&cliff_out.stdout).expect("parse cliff json");
    assert_eq!(cliff_val["tariff_cliff"]["single_turn_crosses"], true);
    assert_eq!(cliff_val["tariff_cliff"]["peak_turn_crosses"], true);
    assert!(cliff_val["tariff_cliff"]["surcharge_usd"].as_f64().unwrap() > 0.0);
    assert!(cliff_val["tariff_cliff"]["warning"]
        .as_str()
        .unwrap()
        .contains("200k tariff cliff"));

    let unpriced_out = Command::new(bin)
        .args([
            "estimate",
            "--prompt",
            "hello",
            "--model",
            "unpriced-custom-model",
            "--no-instructions",
            "--offline",
            "--json",
        ])
        .env("TOKEMON_HOME", home)
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .output()
        .expect("run unpriced estimate");
    assert!(unpriced_out.status.success());
    let unpriced_val: serde_json::Value =
        serde_json::from_slice(&unpriced_out.stdout).expect("parse unpriced json");
    assert_eq!(unpriced_val["pricing_status"], "unpriced");
    assert!(unpriced_val.get("cost").is_none());
}

fn seed_reconcile_sandbox(home: &std::path::Path) {
    use std::fs;

    let cache_dir = home.join(".cache/tokemon");
    let claude_dir = home.join(".claude/projects/proj1");
    let cursor_dir = home.join(".cursor/projects/proj1/agent-transcripts");
    fs::create_dir_all(&cache_dir).expect("create cache dir");
    fs::create_dir_all(&claude_dir).expect("create claude dir");
    fs::create_dir_all(&cursor_dir).expect("create cursor dir");

    fs::write(
        cache_dir.join("pricing.json"),
        r#"{
            "claude-sonnet-4": {
                "input_cost_per_token": 0.000003,
                "output_cost_per_token": 0.000015,
                "cache_read_input_token_cost": 0.0000003,
                "cache_creation_input_token_cost": 0.00000375
            },
            "gpt-4o": {
                "input_cost_per_token": 0.0000025,
                "output_cost_per_token": 0.00001,
                "cache_read_input_token_cost": 0.00000125
            },
            "gemini-2.5-flash": {
                "input_cost_per_token": 0.0000003,
                "output_cost_per_token": 0.0000025
            }
        }"#,
    )
    .expect("write pricing catalog");

    fs::write(
        claude_dir.join("sess.jsonl"),
        concat!(
            "{\"type\":\"assistant\",\"timestamp\":\"2026-03-10T12:00:00Z\",\"requestId\":\"r1\",\"sessionId\":\"s1\",\"message\":{\"id\":\"m1\",\"model\":\"claude-sonnet-4-20250514\",\"usage\":{\"input_tokens\":1000,\"output_tokens\":500,\"cache_read_input_tokens\":200}}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"2026-03-12T12:00:00Z\",\"requestId\":\"r2\",\"sessionId\":\"s2\",\"message\":{\"id\":\"m2\",\"model\":\"gpt-4o\",\"usage\":{\"input_tokens\":800,\"output_tokens\":300,\"cache_read_input_tokens\":200}}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"2026-03-16T12:00:00Z\",\"requestId\":\"r3\",\"sessionId\":\"s3\",\"message\":{\"id\":\"m3\",\"model\":\"gemini-2.5-flash\",\"usage\":{\"input_tokens\":8000,\"output_tokens\":2000}}}\n"
        ),
    )
    .expect("write claude fixture");

    fs::write(
        cursor_dir.join("cur1.jsonl"),
        "{\"timestamp\":\"2026-03-13T12:00:00Z\",\"usage\":{\"inputTokens\":2000,\"outputTokens\":600,\"cacheReadTokens\":2000},\"model\":\"claude-sonnet-4\"}\n",
    )
    .expect("write cursor transcript");
}

fn run_reconcile_in(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_tokemon"))
        .args(args)
        .env("TOKEMON_HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CURSOR_DATA_DIR")
        .env_remove("TOKEMON_CACHE_DIR")
        .env_remove("TOKEMON_CONFIG_DIR")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .expect("run tokemon reconcile")
}

#[test]
fn test_cli_reconcile_anthropic_openai_and_cursor_in_sandbox() {
    use std::fs;

    let sandbox = tempfile::tempdir().expect("tempdir");
    let home = sandbox.path();
    seed_reconcile_sandbox(home);

    let anthropic_csv = home.join("anthropic.csv");
    fs::write(
        &anthropic_csv,
        "\
usage_date_utc,workspace,model,token_type,tokens,cost_usd\n\
2026-03-10,prod,claude-sonnet-4-20250514,uncached_input_tokens,1000,0.003\n\
2026-03-10,prod,claude-sonnet-4-20250514,output_tokens,500,0.0075\n\
2026-03-11,prod,claude-opus-4-6,input_tokens,500,0.0075\n",
    )
    .expect("write anthropic csv");
    let ant_out = run_reconcile_in(
        home,
        &[
            "reconcile",
            "--csv",
            anthropic_csv.to_str().unwrap(),
            "--provider",
            "auto",
            "--client",
            "claude-code",
            "--offline",
            "--format",
            "json",
        ],
    );
    assert!(
        ant_out.status.success(),
        "anthropic stderr: {}",
        String::from_utf8_lossy(&ant_out.stderr)
    );
    let ant_val: serde_json::Value =
        serde_json::from_slice(&ant_out.stdout).expect("parse anthropic json");
    assert_eq!(ant_val["detected_provider"], "anthropic");
    assert_eq!(ant_val["summary"]["billed_tokens"], 2000);
    assert_eq!(ant_val["unmatched_csv_models"][0], "claude-opus-4-6");
    assert_eq!(ant_val["missing_local_dates"][0], "2026-03-11");

    let openai_csv = home.join("openai.csv");
    fs::write(
        &openai_csv,
        "\
start_time,model,input_tokens,input_cached_tokens,output_tokens,cost_usd\n\
1773273600,gpt-4o-2024-08-06,800,200,300,0.012\n",
    )
    .expect("write openai csv");
    let oai_out = run_reconcile_in(
        home,
        &[
            "reconcile",
            openai_csv.to_str().unwrap(),
            "--provider",
            "openai",
            "--offline",
            "--format",
            "json",
        ],
    );
    assert!(oai_out.status.success());
    let oai_val: serde_json::Value =
        serde_json::from_slice(&oai_out.stdout).expect("parse openai json");
    assert_eq!(oai_val["detected_provider"], "openai");
    assert_eq!(oai_val["summary"]["local_tokens"], 1300);
    assert_eq!(oai_val["summary"]["billed_tokens"], 1300);

    let cursor_csv = home.join("cursor.csv");
    fs::write(
        &cursor_csv,
        "\
Date,User,Kind,Model,Max Mode,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost\n\
\"2026-03-13T11:00:00Z\",dev@example.com,Included,claude-sonnet-4,No,0,1000,2000,400,3400,Included\n\
\"2026-03-13T12:00:00Z\",dev@example.com,On-Demand,claude-sonnet-4,No,0,1000,0,200,1200,$0.006\n",
    )
    .expect("write cursor csv");
    let cur_out = run_reconcile_in(
        home,
        &[
            "reconcile",
            cursor_csv.to_str().unwrap(),
            "--provider",
            "cursor",
            "--offline",
            "--format",
            "markdown",
        ],
    );
    assert!(cur_out.status.success());
    let cur_md = String::from_utf8_lossy(&cur_out.stdout);
    assert!(cur_md.contains("| Date | Local Tokens |"), "{cur_md}");
    assert!(cur_md.contains("### By Model"), "{cur_md}");
    assert!(
        cur_md.contains("zero-cost, included, or discounted"),
        "{cur_md}"
    );
}

#[test]
fn test_cli_reconcile_github_generic_and_malformed_errors_in_sandbox() {
    use std::fs;

    let sandbox = tempfile::tempdir().expect("tempdir");
    let home = sandbox.path();
    seed_reconcile_sandbox(home);

    let github_csv = home.join("github.csv");
    fs::write(
        &github_csv,
        "\
date,product,sku,quantity,unit_type,applied_cost_per_quantity,gross_amount,discount_amount,net_amount\n\
2026-03-14,copilot,copilot_premium_request,50,requests,0.04,2.00,2.00,0.00\n\
2026-03-15,copilot,copilot_premium_request,100,requests,0.04,4.00,0.00,4.00\n",
    )
    .expect("write github csv");
    let gh_out = run_reconcile_in(
        home,
        &[
            "reconcile",
            github_csv.to_str().unwrap(),
            "--provider",
            "github",
            "--offline",
            "--json",
        ],
    );
    assert!(gh_out.status.success());
    let gh_val: serde_json::Value =
        serde_json::from_slice(&gh_out.stdout).expect("parse github json");
    assert_eq!(gh_val["detected_provider"], "github");
    assert_eq!(gh_val["summary"]["csv_has_tokens"], false);
    assert_eq!(gh_val["summary"]["csv_has_models"], false);
    assert!((gh_val["summary"]["billed_cost_usd"].as_f64().unwrap() - 4.0).abs() < 1e-9);

    let generic_csv = home.join("generic.csv");
    fs::write(
        &generic_csv,
        "Date,Model,Total Tokens,Amount (USD)\n2026-03-16,gemini-2.5-flash,10000,0.05\n",
    )
    .expect("write generic csv");
    let gen_out = run_reconcile_in(
        home,
        &[
            "reconcile",
            "--file",
            generic_csv.to_str().unwrap(),
            "--provider",
            "generic",
            "--offline",
            "--format",
            "table",
        ],
    );
    assert!(gen_out.status.success());
    let gen_tbl = String::from_utf8_lossy(&gen_out.stdout);
    assert!(gen_tbl.contains("2026-03-16"), "{gen_tbl}");
    assert!(gen_tbl.contains("gemini-2.5-flash"), "{gen_tbl}");
    assert!(gen_tbl.contains("TOTAL"), "{gen_tbl}");

    for (name, body) in [
        ("empty.csv", ""),
        ("header_only.csv", "Date,Model,Cost\n"),
        ("unclosed.csv", "Date,Model,Cost\n\"2026-03-16,gpt-4o,1.0\n"),
        ("unknown.csv", "Foo,Bar\n1,2\n"),
    ] {
        let bad = home.join(name);
        fs::write(&bad, body).expect("write malformed csv");
        assert!(
            !run_reconcile_in(home, &["reconcile", bad.to_str().unwrap(), "--offline"])
                .status
                .success(),
            "expected failure for {name}"
        );
    }
}

#[test]
fn test_cli_quota_status_and_login_guards_in_sandbox() {
    let sandbox = tempfile::tempdir().expect("create sandbox");
    let home = sandbox.path();

    let status_txt = run_in_sandbox(home, &["quota", "status"]);
    assert!(status_txt.status.success());
    let txt = String::from_utf8_lossy(&status_txt.stdout);
    assert!(
        txt.contains("Codex") && txt.contains("Antigravity"),
        "{txt}"
    );

    let status_json = run_in_sandbox(home, &["--json", "quota", "status"]);
    assert!(status_json.status.success());
    let parsed: serde_json::Value =
        serde_json::from_slice(&status_json.stdout).expect("parse quota status json");
    assert_eq!(parsed.as_array().map(Vec::len), Some(2));

    // Login refuses cleanly when offline or inside TOKEMON_HOME sandbox.
    let offline_login = run_in_sandbox(home, &["--offline", "quota", "login"]);
    assert!(!offline_login.status.success());
    let sandbox_login = run_in_sandbox(home, &["quota", "login"]);
    assert!(!sandbox_login.status.success());
}
