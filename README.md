<p align="center">
  <h1 align="center">tokemon</h1>
  <p align="center">
    an LLM <b>tok</b>en <b>mon</b>itor
  </p>
  <p align="center">
    <a href="https://crates.io/crates/tokemon"><img alt="crates.io" src="https://img.shields.io/crates/v/tokemon.svg"></a>
    <a href="https://opensource.org/licenses/MIT"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
    <a href="https://www.rust-lang.org/"><img alt="Built with Rust" src="https://img.shields.io/badge/built%20with-Rust-orange.svg"></a>
    <img alt="20 providers" src="https://img.shields.io/badge/providers-20-green.svg">
  </p>
</p>

---

Unified token usage tracking across all your AI coding tools. `tokemon top` provides a live, continuously updating dashboard of your token usage and costs across 20 different providers (plus custom JSONL sources). It reads local session logs, estimates costs via LiteLLM pricing, and presents beautiful TUI monitoring, static reports, or raw JSON.

![tokemon dashboard](assets/dashboard.png)

## Highlights

- **20 providers + custom sources** — Claude Code, Codex, Gemini CLI, Antigravity, Amp, OpenCode, Cline, Roo Code, Kilo Code, Copilot, Continue, Pi Agent, Kimi, Droid, OpenClaw, Qwen Code, Piebald, Cursor, Hermes Agent, Muse Code (plus declarative sources via `tokemon source`)
- **Auto-discovery** — detects which tools are installed and finds their log directories automatically
- **Cost estimation** — LiteLLM pricing database with three-level model name matching
- **SQLite cache** — parsed data is cached for instant repeated runs and survives log rotation
- **Budget pacemaker** — set daily/weekly/monthly spending limits with progress tracking
- **Status & versioned JSON** — compact one-line summary for shell prompts (`tokemon status`) or stable machine-readable JSON (`tokemon status --json`)
- **Session breakdown** — per-session cost analysis across all providers (`tokemon sessions`)
- **MCP server** — expose usage data to AI tools via Model Context Protocol (`tokemon mcp`)
- **Two display modes** — compact one-row-per-day (default) or detailed per-model breakdown with responsive API Provider and Client columns
- **Filtering** — by provider (`-p`), date range (`--since` / `--until`), frequency (`-f`), sort order (`-o`)
- **JSON & CSV output** — `--json` or `--csv` for piping to `jq` or downstream tools
- **Parallel parsing** — multi-threaded file processing with [rayon](https://github.com/rayon-rs/rayon)
- **Configurable** — persistent preferences via `~/.config/tokemon/config.toml`
- **Extensible** — adding a new source is ~20 lines of Rust

## Installation

### From crates.io (recommended)

```bash
cargo install tokemon              # latest stable
cargo install tokemon --version 0.5.0   # specific version
```

### Via Homebrew (macOS / Linux)

```bash
brew install mm65x/tap/tokemon
```

### Pre-built binaries

Download from [GitHub Releases](https://github.com/mm65x/tokemon/releases) for Linux (x86/ARM), macOS (Intel/Apple Silicon), and Windows.

Or use [cargo-binstall](https://github.com/cargo-bins/cargo-binstall) for automatic binary downloads:

```bash
cargo binstall tokemon             # latest stable
cargo binstall tokemon@0.5.0       # specific version
```

### From source

Requires [Rust 1.83+](https://rustup.rs/).

```bash
git clone https://github.com/mm65x/tokemon.git
cd tokemon
cargo install --path .
```

### macOS menu-bar app (local alpha)

The repository includes an optional macOS 13+ menu-bar client. It runs entirely on
the local machine and reads the versioned status document from the installed
`tokemon` executable. The client always requests offline status data, so it does
not start a daemon, open a network connection, or require provider credentials.

Build and launch it from the repository:

```bash
swift build --package-path macos -c release
macos/.build/release/TokemonMenuBar &
```

For a user-local install, copy the release executable to a stable path and
launch that path:

```bash
mkdir -p "$HOME/.local/bin"
install -m 755 macos/.build/release/TokemonMenuBar "$HOME/.local/bin/TokemonMenuBar"
"$HOME/.local/bin/TokemonMenuBar" &
```

### Linux & Windows taskbar / system-tray UI

`tokemon tray` runs a native system-tray / taskbar icon directly from the main `tokemon` binary with zero extra runtime dependencies:

- **Linux**: Native D-Bus `StatusNotifierItem` + `DBusMenu` tray icon (KDE Plasma, GNOME with AppIndicator, XFCE, Waybar, Hyprland, Sway, Cinnamon, MATE), desktop budget alerts (`org.freedesktop.Notifications`), Waybar/Polybar JSON mode (`tokemon tray --waybar`), and XDG login autostart.
- **Windows**: Native Win32 Notification Area taskbar icon (`Shell_NotifyIconW`) with dynamic 32×32 PNG icon rendering, live hover tooltip, cascading context menus (Scope, Metric, Icon Style, Top 5 Models, Provider filters, Copy Summary, Open Dashboard), Explorer-restart recovery, budget balloon alerts, `--detach`, and Startup folder autostart.

```bash
tokemon tray                           # run native system tray on Linux or Windows
tokemon tray --style traffic-light     # budget-colored status icon (color | monochrome | traffic-light)
tokemon tray --waybar                  # emit Waybar / Polybar custom-module JSON
tokemon tray --install-autostart       # enable login autostart (XDG .desktop / Windows Startup)
tokemon tray --detach                  # hide console window on Windows
```

Remove the local install with `rm "$HOME/.local/bin/TokemonMenuBar"`. The
source checkout and Rust CLI are unaffected.

The menu shows a headline metric, scope, refresh time, and clear empty/error
states. Open **Preferences…** to choose the executable path, metric (tokens,
cost, or combined), scope (today, week, month, or all time), refresh interval,
and an optional comma-separated provider allow-list. Leave the provider field
blank to include every provider. Names are trimmed and de-duplicated before
being passed as repeatable provider filters to the local status command.
Cost is labelled unavailable when the status response has no pricing table rather
than presenting an unpriced zero. **Open dashboard** launches the detailed local
view in a terminal window.

This is an opt-in local alpha while the menu-bar packaging, signing, and
distribution workflow are developed separately.

#### Troubleshooting

- **Executable not found:** build or install `tokemon`, then leave the path
  blank to use `PATH`, or select the full path in **Preferences…**.
- **Path is not executable:** choose the executable file itself, not its
  containing directory, and ensure it has execute permission.
- **Cost unavailable:** the local status response did not have a pricing table;
  token totals remain available and no zero-cost estimate is shown.
- **Incompatible or malformed status:** update the CLI and applet together; the
  applet rejects unknown schema versions instead of guessing at fields.
- **Stale result after a failure:** the last successful result remains visible
  with an orange error message while the next scheduled refresh is pending.

## Quick Start

```bash
# Launch the live monitoring dashboard (default view: today)
tokemon top

# See which providers are installed
tokemon discover

# Daily static usage report
tokemon report

# Per-model breakdown view
tokemon report -d breakdown

# Weekly or monthly report
tokemon report -f weekly
tokemon report -f monthly --json

# Budget overview
tokemon budget

# Subscription quota: how much of each 5-hour / weekly limit is left
# (Codex from its local session logs, Antigravity via the `agy` CLI)
tokemon quota
tokemon quota --json
tokemon quota status
tokemon quota login               # sign in via provider CLI (or `:login` inside `tokemon top`)
tokemon quota login --no-browser  # print sign-in URL and paste auth code

# Per-session cost breakdown
tokemon sessions

# Statusline for shell prompts (or --json for structured data)
tokemon status
# $42.17 | 1.2B | 1 provider | today

tokemon status --burn-rate
# $42.17 | 1.2B | 1 provider | today | $1.42/hr · 14.5K/m

tokemon status -f weekly
# $313 | 8.4B | 2 providers | this week

tokemon status --json

# Check for or install new releases
tokemon update --check
tokemon update
```

## Usage

```
tokemon [OPTIONS] <COMMAND>

Commands:
  top          Live monitoring dashboard
  report       Generate a static usage report (table, json, or csv)
  status       Compact one-line status for shell prompts (or versioned JSON with --json)
  budget       Show spending vs configured limits
  sessions     Show per-session cost breakdown
  discover     List auto-detected providers on this machine
  init         Generate default config file at ~/.config/tokemon/config.toml
  source       Manage declarative local usage sources
  config       Open the interactive configuration editor
  prune        Delete old preserved data from the cache
  update       Check for or install the latest tokemon release
  mcp          Start MCP server over stdio, or print client setup config (mcp config)
  help         Print this message or the help of the given subcommand(s)

Options:
  -f, --frequency <FREQ>  daily (default), weekly, or monthly
  -d, --display <MODE>    compact (default) or breakdown
  -p, --provider <NAME>   Filter by provider (repeatable)
      --since <DATE>      Start date (YYYY-MM-DD)
      --until <DATE>      End date (YYYY-MM-DD)
      --no-cost           Skip cost calculation
      --offline           Use cached pricing only
      --refresh           Force re-discovery of files
      --reparse           Force re-parse of all files from disk
  -o, --order <ORDER>     asc (default) or desc
      --json              Output as JSON
      --csv               Output as CSV
```

## Configuration

```bash
tokemon init
# Creates ~/.config/tokemon/config.toml
```

```toml
default_command = "daily"
default_format = "table"
breakdown = false
no_cost = false
offline = false
providers = []
sort_order = "asc"
refresh = false
reparse = false
tick_interval = 0
timezone = "utc"
show_sparklines = true
sparkline_metric = "tokens"
today_bucket_mins = 10
week_bucket_hours = 4
month_bucket_days = 1

[budget]
daily = 50.0      # $50/day limit
weekly = 250.0    # $250/week limit
monthly = 800.0   # $800/month limit

[columns]
date = true
model = true
api_provider = true
client = true
input = true
output = true
cache_write = true
cache_read = true
cache_hit = true
thinking = true
requests = true
total_tokens = true
cost = true
```

CLI flags always override config values.

### Local pricing overrides

Create `~/.config/tokemon/pricing_override.json` to replace downloaded prices or add custom models:

```json
{
  "custom-model": {
    "input_cost_per_token": 0.000001,
    "output_cost_per_token": 0.000004,
    "cache_read_cost": 0.0000001,
    "cache_creation_cost": 0.00000125
  }
}
```

Prices are in USD per token. Entries are merged by exact model key after the base pricing data is loaded. Supplied fields replace base values, while omitted fields keep their base values. The file is optional and changes take effect the next time `tokemon` starts.

### Guided custom-source setup

Run `tokemon source configure` to open the interactive source editor. It can create a generic JSONL template or a nested-usage template, edit the root paths and dotted JSON mappings, test a definition against bounded local discovery, and save validated definitions under the configuration directory. Invalid definitions are rejected before saving; the editor never executes commands or writes to a source log.

Use `n` or `N` to add a template, `Enter` to edit a field, `t` to test, `s` to save, `d` to delete, and `Esc` to close. Roots accept comma-separated absolute paths or `~/` paths. You can also set `format = "antigravity"` in a TOML definition (`schema_version`, `name`, `display_name`, `format`, `roots`) to register additional Antigravity-compatible `brain` directories as their own named provider, or set `TOKEMON_ANTIGRAVITY_DIRS` to include extra `brain` roots under `antigravity`. This makes it possible to add a compatible local harness without changing the binary.

## Supported Providers

| Provider | Log Location | Format |
|----------|-------------|--------|
| Claude Code | `~/.claude/projects/{project}/{uuid}.jsonl` | JSONL |
| Codex CLI | `~/.codex/sessions/YYYY/MM/DD/*.jsonl` | JSONL |
| Gemini CLI | `~/.gemini/tmp/{project}/chats/session-*.json` | JSON |
| Antigravity | `~/.gemini/antigravity{,-cli}/brain/*/.system_generated/logs/transcript.jsonl` (tokens), `~/.gemini/antigravity{,-cli}/conversations/*.db` (model), plus `TOKEMON_ANTIGRAVITY_DIRS` | JSONL + SQLite |
| Amp | `~/.local/share/amp/threads/` | JSONL |
| OpenCode | `~/.local/share/opencode/opencode.db` | SQLite |
| Cline | VSCode globalStorage | JSON |
| Roo Code | VSCode globalStorage | JSON |
| Kilo Code | VSCode globalStorage | JSON |
| Copilot | VSCode globalStorage telemetry directories | JSONL |
| Continue | `~/.continue/dev_data/*/tokensGenerated.jsonl` | JSONL |
| Cursor | `~/.config/tokscale/cursor-cache/usage*.csv` | CSV |
| Qwen Code | `~/.qwen/tmp/{project}/session.json` | JSON |
| Pi Agent | `~/.pi/agent/sessions/{project}/*.jsonl` | JSONL |
| Kimi | `~/.kimi/sessions/` | JSONL |
| Droid | `~/.factory/sessions/` | JSONL |
| OpenClaw | `~/.openclaw/sessions/` | JSONL |
| Hermes Agent | `~/.hermes/state.db` and `~/.hermes/profiles/*/state.db` (`$HERMES_HOME` override) | SQLite |
| Muse Code | `~/.local/share/muse/sessions/YYYY/MM/DD/*/session.jsonl` (`$XDG_DATA_HOME` override) | JSONL |
| Piebald | `~/Library/Application Support/piebald/app.db` | SQLite (stub) |

Adding a new source requires implementing the `Source` trait — see `src/source/jsonl_source.rs` for a template that covers most JSONL-based tools in ~20 lines.

## Development

```bash
make help          # Show available targets
make build         # Build release binary
make test          # Run tests
make lint          # Run pedantic clippy
make fmt           # Format code
make check         # Run full verification (fmt, clippy, Rust/Swift tests, smoke)
make ci            # Run local CI checks
make dev-install   # Build release binary and install locally
```

## Architecture

```
src/
├── main.rs              # CLI entry and command dispatch
├── lib.rs               # Library entry point
├── cli.rs               # clap argument definitions
├── config.rs            # TOML config loading and validation
├── types.rs             # Core data types (Record, ModelUsage, etc.)
├── error.rs             # Error types
├── cache.rs             # SQLite cache layer
├── pipeline.rs          # Shared data loading orchestration (used by CLI and MCP)
├── display.rs           # Name translation (client, model, API provider)
├── pacemaker.rs         # Budget tracking and limits
├── timestamp.rs         # Shared timestamp parsing
├── cost.rs              # Pricing engine
├── rollup.rs            # Daily/weekly/monthly grouping
├── dedup.rs             # Hash-based deduplication
├── render/              # Table, CSV, and JSON rendering
├── tui/                 # Terminal UI dashboard (`tokemon top`)
│   ├── app.rs           # Core state and event loop
│   ├── watcher.rs       # Background file modification watcher
│   ├── settings_state.rs# Configuration settings state
│   ├── sparkline_data.rs# Rendering sparklines
│   ├── theme.rs         # TUI color palette
│   └── widgets/         # TUI components (usage table, summary cards)
├── mcp.rs               # MCP server (tools, resources, prompts, watcher, client config)
├── paths.rs             # Platform-specific path resolution
├── update.rs            # Self-update checker and release installer
└── source/
    ├── mod.rs            # Source trait and SourceSet
    ├── discover.rs       # Bounded read_dir file discovery utilities
    ├── jsonl_source.rs   # Generic JSONL source
    ├── cline_format.rs   # Shared Cline-format parser
    └── ...               # One file per provider
```

## License

MIT
