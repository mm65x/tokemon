# Tokemon - Future Features Roadmap

Planned features and platform integrations, organized by priority.

## High Priority

### HTTP Proxy Mode
Intercept LLM API calls in real-time by setting `BASE_URL` to a local proxy . Captures usage data at the wire level, independent of log file formats.
- Implementation: `hyper` reverse proxy + `tokio` async runtime
- Config: `tokemon proxy --port 8080 --upstream https://api.anthropic.com`

### Provider API Polling
Query provider billing/usage APIs directly for accurate cost data:
- Claude: `api.anthropic.com/v1/organizations/usage`
- OpenAI/Codex: `api.openai.com/v1/usage`
- OpenRouter: `openrouter.ai/api/v1/credits`
- Google AI: Vertex AI billing API

## Medium Priority

### macOS Menu Bar App
Phase 1 local alpha is implemented in `macos/` with:
- Quick usage summary in the menu dropdown
- Tokens, cost, and combined headline metrics
- Today, week, month, and all-time scopes using UTC date boundaries
- Configurable executable path, refresh interval, metric, and scope
- Explicit empty, error, timeout, and unavailable-cost states

Remaining work is packaging, signing, distribution, and budget notifications.
Provider filtering is available from Preferences. The alpha intentionally
invokes the local status command
directly and does not add a daemon, IPC layer, telemetry, or network service.

## Lower Priority

### VS Code Extension
Webview dashboard showing:
- Session cost in status bar
- Per-file token attribution
- Usage charts

### System Tray Icon (Cross-platform)
- Windows/Linux equivalent of menu bar app
- More advanced provider configuration
- Budget notifications

### Cloud Dashboard / Cross-machine Sync
Web dashboard aggregating usage across machines. Optional sync via cloud storage or simple server.

### PDF Export
Export formatted PDF reports for expense reporting and team billing (`--csv` and `--json` are already supported).

### Piebald SQLite Support
Reverse-engineer Piebald's `app.db` schema to parse usage data (rusqlite is already a dependency).

### Copilot Token Estimation
Estimate token counts for Copilot chat sessions that lack telemetry token metadata.
