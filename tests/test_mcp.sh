#!/usr/bin/env bash
# MCP server integration test
# Sends JSON-RPC requests to `tokemon mcp` and validates responses.
set -euo pipefail

TOKEMON="${1:-./target/release/tokemon}"
PASS=0
FAIL=0

check() {
    local label="$1"
    local input="$2"
    local expected="$3"

    local output
    output=$(echo "$input" | "$TOKEMON" mcp 2>/dev/null)

    if echo "$output" | grep -qF "$expected"; then
        echo "  PASS: $label"
        PASS=$((PASS + 1))
    else
        echo "  FAIL: $label"
        echo "    expected to contain: $expected"
        echo "    got: $output"
        FAIL=$((FAIL + 1))
    fi
}

check_jq() {
    local label="$1"
    local input="$2"
    local jq_expr="$3"

    local output
    output=$(echo "$input" | "$TOKEMON" mcp 2>/dev/null)

    if echo "$output" | python3 -c "import sys,json; d=json.load(sys.stdin); assert $jq_expr, f'assertion failed: {d}'" 2>/dev/null; then
        echo "  PASS: $label"
        PASS=$((PASS + 1))
    else
        echo "  FAIL: $label"
        echo "    assertion: $jq_expr"
        echo "    got: $output"
        FAIL=$((FAIL + 1))
    fi
}

echo "=== MCP Server Tests ==="
echo ""

# --- Protocol tests ---
echo "Protocol:"

check "initialize returns protocol version" \
    '{"jsonrpc":"2.0","method":"initialize","id":1}' \
    '"protocolVersion"'

check "initialize returns server info" \
    '{"jsonrpc":"2.0","method":"initialize","id":1}' \
    '"name":"tokemon"'

check "unknown method returns error" \
    '{"jsonrpc":"2.0","method":"nonexistent","id":99}' \
    '"Method not found: nonexistent"'

check "parse error on invalid JSON" \
    'not json at all' \
    '"Parse error'

check_jq "ping returns empty result" \
    '{"jsonrpc":"2.0","method":"ping","id":10}' \
    'd["result"] == {}'

check_jq "initialize negotiates newer protocol version" \
    '{"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion":"2025-06-18"},"id":11}' \
    'd["result"]["protocolVersion"] == "2025-06-18" and d["result"]["capabilities"]["resources"]["subscribe"] is True'

# --- tools/list ---
echo ""
echo "tools/list:"

check "lists get_usage_today" \
    '{"jsonrpc":"2.0","method":"tools/list","id":2}' \
    '"get_usage_today"'

check "lists get_usage_period" \
    '{"jsonrpc":"2.0","method":"tools/list","id":2}' \
    '"get_usage_period"'

check "lists get_budget_status" \
    '{"jsonrpc":"2.0","method":"tools/list","id":2}' \
    '"get_budget_status"'

check "lists get_session_cost" \
    '{"jsonrpc":"2.0","method":"tools/list","id":2}' \
    '"get_session_cost"'

check "lists get_burn_rate" \
    '{"jsonrpc":"2.0","method":"tools/list","id":2}' \
    '"get_burn_rate"'

check "lists list_sessions" \
    '{"jsonrpc":"2.0","method":"tools/list","id":2}' \
    '"list_sessions"'

check "lists get_model_breakdown" \
    '{"jsonrpc":"2.0","method":"tools/list","id":2}' \
    '"get_model_breakdown"'

check "lists get_providers" \
    '{"jsonrpc":"2.0","method":"tools/list","id":2}' \
    '"get_providers"'

check_jq "returns 8 read-only annotated tools" \
    '{"jsonrpc":"2.0","method":"tools/list","id":2}' \
    'len(d["result"]["tools"]) == 8 and all(t["annotations"]["readOnlyHint"] is True for t in d["result"]["tools"])'

# --- tools/call: get_usage_today ---
echo ""
echo "tools/call:"

check_jq "get_usage_today returns date and cost" \
    '{"jsonrpc":"2.0","method":"tools/call","params":{"name":"get_usage_today","arguments":{}},"id":3}' \
    '"date" in json.loads(d["result"]["content"][0]["text"]) and "cost_usd" in json.loads(d["result"]["content"][0]["text"])'

check_jq "get_usage_today returns total_tokens" \
    '{"jsonrpc":"2.0","method":"tools/call","params":{"name":"get_usage_today","arguments":{}},"id":3}' \
    '"total_tokens" in json.loads(d["result"]["content"][0]["text"])'

# --- tools/call: get_usage_period ---

check_jq "get_usage_period returns summaries" \
    '{"jsonrpc":"2.0","method":"tools/call","params":{"name":"get_usage_period","arguments":{"period":"daily"}},"id":4}' \
    '"summaries" in json.loads(d["result"]["content"][0]["text"])'

check_jq "get_usage_period with since filter works" \
    '{"jsonrpc":"2.0","method":"tools/call","params":{"name":"get_usage_period","arguments":{"since":"2099-01-01"}},"id":5}' \
    'json.loads(d["result"]["content"][0]["text"])["total_tokens"] == 0'

check "get_usage_period rejects invalid period" \
    '{"jsonrpc":"2.0","method":"tools/call","params":{"name":"get_usage_period","arguments":{"period":"yearly"}},"id":51}' \
    '"isError":true'

# --- tools/call: get_budget_status ---

check_jq "get_budget_status returns valid JSON" \
    '{"jsonrpc":"2.0","method":"tools/call","params":{"name":"get_budget_status","arguments":{}},"id":6}' \
    'isinstance(json.loads(d["result"]["content"][0]["text"]), dict)'

# --- tools/call: get_session_cost ---

check "get_session_cost with invalid session returns error" \
    '{"jsonrpc":"2.0","method":"tools/call","params":{"name":"get_session_cost","arguments":{"session_id":"nonexistent-session-xyz"}},"id":7}' \
    '"isError":true'

check "get_session_cost with empty session_id returns error" \
    '{"jsonrpc":"2.0","method":"tools/call","params":{"name":"get_session_cost","arguments":{"session_id":""}},"id":71}' \
    '"isError":true'

# --- tools/call: new tools ---

check_jq "get_burn_rate returns live and today_active_pace" \
    '{"jsonrpc":"2.0","method":"tools/call","params":{"name":"get_burn_rate","arguments":{}},"id":72}' \
    '"cost_per_hour" in json.loads(d["result"]["content"][0]["text"]) and "today_active_pace" in json.loads(d["result"]["content"][0]["text"])'

check_jq "list_sessions returns sorted sessions" \
    '{"jsonrpc":"2.0","method":"tools/call","params":{"name":"list_sessions","arguments":{"sort":"cost","limit":5}},"id":73}' \
    'len(json.loads(d["result"]["content"][0]["text"])["sessions"]) > 0'

check_jq "get_model_breakdown returns grouped models" \
    '{"jsonrpc":"2.0","method":"tools/call","params":{"name":"get_model_breakdown","arguments":{"group_by":"model"}},"id":74}' \
    'len(json.loads(d["result"]["content"][0]["text"])["models"]) > 0'

check_jq "get_providers returns detected providers" \
    '{"jsonrpc":"2.0","method":"tools/call","params":{"name":"get_providers","arguments":{}},"id":75}' \
    'json.loads(d["result"]["content"][0]["text"])["total_providers"] >= 18'

check "unknown tool returns error" \
    '{"jsonrpc":"2.0","method":"tools/call","params":{"name":"fake_tool","arguments":{}},"id":8}' \
    'Unknown tool: fake_tool'

# --- resources & prompts ---
echo ""
echo "Resources & Prompts:"

check_jq "resources/list returns 6 resources" \
    '{"jsonrpc":"2.0","method":"resources/list","id":80}' \
    'len(d["result"]["resources"]) == 6'

check_jq "resources/read tokemon://usage/today returns JSON content" \
    '{"jsonrpc":"2.0","method":"resources/read","params":{"uri":"tokemon://usage/today"},"id":81}' \
    'd["result"]["contents"][0]["mimeType"] == "application/json" and "total_tokens" in json.loads(d["result"]["contents"][0]["text"])'

check_jq "prompts/list returns 2 prompts" \
    '{"jsonrpc":"2.0","method":"prompts/list","id":82}' \
    'len(d["result"]["prompts"]) == 2'

check_jq "prompts/get cost_summary returns user message" \
    '{"jsonrpc":"2.0","method":"prompts/get","params":{"name":"cost_summary","arguments":{"period":"week"}},"id":83}' \
    'd["result"]["messages"][0]["role"] == "user"'

# --- client config snippet ---
if "$TOKEMON" mcp --json config --client claude-desktop | python3 -c 'import sys,json; d=json.load(sys.stdin); assert d["client"]=="claude-desktop" and "mcpServers" in d["snippet"]' 2>/dev/null; then
    echo "  PASS: mcp config prints claude-desktop snippet JSON"
    PASS=$((PASS + 1))
else
    echo "  FAIL: mcp config output invalid"
    FAIL=$((FAIL + 1))
fi

# --- Multi-message test ---
echo ""
echo "Multi-message:"

MULTI_INPUT='{"jsonrpc":"2.0","method":"initialize","id":1}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","method":"notifications/cancelled"}
{"jsonrpc":"2.0","method":"tools/list","id":2}'

MULTI_OUTPUT=$(echo "$MULTI_INPUT" | "$TOKEMON" mcp 2>/dev/null)
LINE_COUNT=$(echo "$MULTI_OUTPUT" | wc -l | tr -d ' ')

if [ "$LINE_COUNT" -eq 2 ]; then
    echo "  PASS: multi-message returns 2 responses (notifications ignored cleanly)"
    PASS=$((PASS + 1))
else
    echo "  FAIL: multi-message expected 2 lines, got $LINE_COUNT"
    echo "    output: $MULTI_OUTPUT"
    FAIL=$((FAIL + 1))
fi

# --- Summary ---
echo ""
TOTAL=$((PASS + FAIL))
echo "Results: $PASS/$TOTAL passed"
if [ "$FAIL" -gt 0 ]; then
    echo "FAILED ($FAIL failures)"
    exit 1
else
    echo "ALL PASSED"
fi
