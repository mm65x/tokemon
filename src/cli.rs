use chrono::NaiveDate;
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DisplayMode {
    /// Per-model breakdown rows
    Breakdown,
    /// One row per date compact view
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SortOrder {
    /// Oldest first
    Asc,
    /// Newest first
    Desc,
}

#[derive(Parser)]
#[command(
    name = "tokemon",
    version,
    about = "Unified LLM token usage tracking across all providers"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,

    /// Aggregation frequency: daily, weekly, or monthly
    #[arg(short = 'f', long, global = true, value_enum)]
    pub frequency: Option<Frequency>,

    /// Output as JSON instead of table
    #[arg(long, global = true)]
    pub json: bool,

    /// Output as CSV
    #[arg(long, global = true, conflicts_with = "json")]
    pub csv: bool,

    /// Display mode: breakdown (per-model) or compact (per-date)
    #[arg(short = 'd', long, global = true, value_enum)]
    pub display: Option<DisplayMode>,

    /// Filter by provider (repeatable: -p claude-code -p codex)
    #[arg(short = 'p', long = "provider", global = true)]
    pub providers: Vec<String>,

    /// Show usage since this date (YYYY-MM-DD)
    #[arg(long, global = true)]
    pub since: Option<NaiveDate>,

    /// Show usage until this date (YYYY-MM-DD)
    #[arg(long, global = true)]
    pub until: Option<NaiveDate>,

    /// Skip cost calculation (faster, shows tokens only)
    #[arg(long, global = true)]
    pub no_cost: bool,

    /// Don't fetch remote pricing data (use cached/offline)
    #[arg(long, global = true)]
    pub offline: bool,

    /// Sort order: asc (oldest first) or desc (newest first)
    #[arg(short = 'o', long, global = true, value_enum)]
    pub order: Option<SortOrder>,

    /// Force re-discovery of files (ignore cache freshness)
    #[arg(long, global = true)]
    pub refresh: bool,

    /// Force re-parse of all files (ignore cached data)
    #[arg(long, global = true)]
    pub reparse: bool,

    /// Display currency code (e.g. USD, EUR, GBP, JPY)
    #[arg(long, global = true, value_name = "CODE")]
    pub currency: Option<String>,

    /// Custom FX rate relative to 1 USD (overrides cached/fetched rates)
    #[arg(long, global = true, value_name = "RATE")]
    pub fx_rate: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Table,
    Json,
    Csv,
    Markdown,
    Toon,
}

impl Cli {
    /// Resolve aggregation frequency from CLI flag and config default.
    #[must_use]
    pub fn frequency(&self, config: &crate::config::Config) -> Frequency {
        self.frequency.unwrap_or(match config.default_command {
            crate::config::DefaultCommand::Daily => Frequency::Daily,
            crate::config::DefaultCommand::Weekly => Frequency::Weekly,
            crate::config::DefaultCommand::Monthly => Frequency::Monthly,
        })
    }

    /// Resolve output format from CLI flags and config default.
    #[must_use]
    pub fn output_format(&self, config: &crate::config::Config) -> OutputFormat {
        if self.json {
            OutputFormat::Json
        } else if self.csv {
            OutputFormat::Csv
        } else {
            match config.default_format.to_ascii_lowercase().as_str() {
                "json" => OutputFormat::Json,
                "csv" => OutputFormat::Csv,
                _ => OutputFormat::Table,
            }
        }
    }

    /// Resolve output format for `report` considering `--md` and `--toon` flags.
    #[must_use]
    pub fn report_output_format(
        &self,
        config: &crate::config::Config,
        md: bool,
        toon: bool,
    ) -> OutputFormat {
        if md {
            OutputFormat::Markdown
        } else if toon {
            OutputFormat::Toon
        } else {
            self.output_format(config)
        }
    }

    /// Resolve display mode from CLI flag and config default
    pub fn display_mode(&self, config: &crate::config::Config) -> DisplayMode {
        self.display.unwrap_or({
            if config.breakdown {
                DisplayMode::Breakdown
            } else {
                DisplayMode::Compact
            }
        })
    }

    /// Whether to use descending sort order
    pub fn is_desc(&self, config: &crate::config::Config) -> bool {
        match self.order {
            Some(SortOrder::Desc) => true,
            Some(SortOrder::Asc) => false,
            None => config.sort_order == crate::config::ConfigSortOrder::Desc,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Frequency {
    /// Daily aggregation
    Daily,
    /// Weekly aggregation
    Weekly,
    /// Monthly aggregation
    Monthly,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Generate a static usage report (table, json, csv, markdown, or toon)
    Report {
        /// Relative date window: 7d, 30d, today, yesterday, week (or Nd)
        #[arg(long, value_name = "SPEC", conflicts_with = "since")]
        last: Option<String>,
        /// Limit output to top N models/periods by cost
        #[arg(long, value_name = "N")]
        top: Option<usize>,
        /// Omit zero-token and zero-cost rows
        #[arg(long)]
        hide_zero: bool,
        /// Output as GitHub-flavored Markdown tables
        #[arg(long, conflicts_with_all = ["json", "csv"])]
        md: bool,
        /// Output in compact Token-Oriented Object Notation (TOON)
        #[arg(long, conflicts_with_all = ["json", "csv", "md"])]
        toon: bool,
    },
    /// Compact one-line status for shell prompts (or versioned JSON with --json)
    Status {
        /// Include rolling 60-minute burn rate ($/hr and tok/min)
        #[arg(long)]
        burn_rate: bool,
        /// Custom output template using {cost}, {tokens}, {providers}, {period}, {budget}, {burn}, {cache}
        #[arg(long, value_name = "TEMPLATE", conflicts_with = "json")]
        format: Option<String>,
        /// Exit with status code: 0=ok, 10=near budget (>=80%), 11=over budget (>=100%), 20=empty
        #[arg(long)]
        exit_code: bool,
        /// Atomically write status JSON to PATH
        #[arg(long, value_name = "PATH")]
        write_state: Option<PathBuf>,
    },
    /// Show budget progress against configured limits
    Budget,
    /// Show remaining subscription quota (5-hour and weekly limits) or sign in to quota CLIs
    Quota {
        /// Optional quota subcommand (`login` or `status`)
        #[command(subcommand)]
        command: Option<QuotaCommands>,
    },
    /// List auto-detected providers on this machine
    Discover,
    /// Run diagnostic checks on provider paths, pricing catalog, retention, and totals
    Doctor,
    /// Generate default config file at ~/.config/tokemon/config.toml
    Init,
    /// Manage declarative local usage sources
    Source {
        #[command(subcommand)]
        command: SourceCommands,
    },
    /// Open interactive config editor, or get/set/list/path keys from the CLI
    Config {
        #[command(subcommand)]
        command: Option<ConfigCommands>,
    },
    /// Generate shell completion scripts
    Completions {
        /// Target shell (bash, zsh, fish, powershell, elvish)
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Show per-session cost breakdown
    Sessions {
        /// Show top N sessions by cost
        #[arg(long, default_value = "20")]
        top: usize,
    },
    /// Delete old preserved data from the cache
    Prune {
        /// Delete preserved entries before this date (YYYY-MM-DD)
        #[arg(long)]
        before: NaiveDate,
    },
    /// Export usage records to a portable checksummed JSON archive (or stdout)
    Export {
        /// Output archive file path (prints JSON archive to stdout when omitted)
        output: Option<PathBuf>,
    },
    /// Import usage records from a portable tokemon JSON archive as preserved entries
    Import {
        /// Archive JSON file created by `tokemon export`
        input: PathBuf,
        /// Verify checksum and preview import counts without modifying the cache
        #[arg(long)]
        dry_run: bool,
    },
    /// Start MCP (Model Context Protocol) server over stdio, or print client setup config
    Mcp {
        /// Optional MCP subcommand (omit to run the stdio MCP server)
        #[command(subcommand)]
        command: Option<McpCommands>,
        /// Disable the in-process background cache-warming watcher
        #[arg(long)]
        no_watch: bool,
        /// Background watcher fallback poll interval in seconds (default: 5)
        #[arg(long, default_value = "5")]
        watch_interval: u64,
    },
    /// Check for or install the latest tokemon release (uses cargo when installed via cargo)
    Update {
        /// Check for available updates without installing
        #[arg(long)]
        check: bool,
        /// Install a specific version (e.g. 0.5.0)
        #[arg(long)]
        version: Option<String>,
        /// Include pre-release versions
        #[arg(long)]
        prerelease: bool,
        /// Reinstall even if already on the target or newer version, or override install-path guard
        #[arg(long)]
        force: bool,
        /// Allow installing a release that does not publish SHA256SUMS.txt
        #[arg(long)]
        allow_unverified: bool,
    },
    /// Live monitoring dashboard
    Top {
        /// Initial view: today, week, or month
        #[arg(long, default_value = "today")]
        view: String,

        /// Data refresh interval in seconds (0 = use config or default of 2s)
        #[arg(long, default_value = "0")]
        interval: u64,

        /// Launch with built-in sample data without reading local logs or cache
        #[arg(long)]
        sample: bool,
    },
    /// Native Linux & Windows taskbar / system-tray UI (plus Waybar JSON output)
    Tray {
        /// Initial reporting window: today, week, month, or all
        #[arg(long, value_enum)]
        scope: Option<crate::tray::model::TrayScope>,

        /// Primary metric: both, cost, or tokens
        #[arg(long, value_enum)]
        metric: Option<crate::tray::model::TrayMetric>,

        /// Tray icon style: color, monochrome, or traffic-light
        #[arg(long, value_enum)]
        style: Option<crate::tray::model::TrayIconStyle>,

        /// Refresh interval in seconds (5..=3600; default from tray.toml or 60s)
        #[arg(long)]
        interval: Option<u64>,

        /// Disable budget threshold desktop notifications
        #[arg(long)]
        no_notifications: bool,

        /// Print the current tray summary once and exit
        #[arg(long, conflicts_with = "waybar")]
        once: bool,

        /// Print Waybar / Polybar custom-module JSON once and exit
        #[arg(long, conflicts_with = "once")]
        waybar: bool,

        /// Install a login autostart entry (Linux XDG .desktop / Windows Startup)
        #[arg(long, conflicts_with = "uninstall_autostart")]
        install_autostart: bool,

        /// Remove the login autostart entry
        #[arg(long, conflicts_with = "install_autostart")]
        uninstall_autostart: bool,

        /// Detach from the console window on Windows
        #[arg(long)]
        detach: bool,
    },
    /// Stream recent and live multi-agent usage turns in real time (read-only)
    Tail(TailArgs),
    /// Estimate preflight token usage and cost before running an agent session
    Estimate(EstimateArgs),
    /// Reconcile local tracked usage against a provider billing/usage CSV export
    Reconcile(ReconcileArgs),
}

/// Subcommands under `tokemon quota`.
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum QuotaCommands {
    /// Sign in to a subscription provider CLI (e.g. Antigravity `agy login`)
    Login {
        /// Provider to sign in to (`antigravity` / `agy`, or `codex`); auto-selects when omitted
        #[arg(value_name = "PROVIDER")]
        provider: Option<String>,
        /// Print the sign-in URL and paste the authorization code instead of opening a browser
        #[arg(long)]
        no_browser: bool,
        /// Only inspect current CLI sign-in status without launching an interactive login
        #[arg(long)]
        status: bool,
    },
    /// Inspect CLI installation and authentication status for quota providers
    Status,
}

/// Output format for `tokemon tail`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TailFormat {
    /// Rich multi-field human-readable stream
    Pretty,
    /// Dense single-line human-readable stream
    Compact,
    /// JSON snapshot (with --once) or JSON objects while streaming
    Json,
    /// Newline-delimited JSON objects (one event per line)
    Ndjson,
}

/// Arguments for `tokemon tail`.
#[derive(clap::Args, Debug, Clone)]
pub struct TailArgs {
    /// Filter by model substring (case-insensitive)
    #[arg(long, value_name = "FILTER")]
    pub model: Option<String>,

    /// Number of recent matching turns to emit on startup (0 = none)
    #[arg(
        long,
        default_value_t = 10,
        value_name = "N",
        conflicts_with = "no_backlog"
    )]
    pub last: usize,

    /// Skip historical backlog on startup; emit only new turns and deltas
    #[arg(long)]
    pub no_backlog: bool,

    /// Fallback poll interval in milliseconds for detecting file or SQLite WAL updates
    #[arg(long, default_value_t = 500, value_name = "MS")]
    pub interval: u64,

    /// Emit matching backlog/snapshot and exit immediately without watching
    #[arg(long)]
    pub once: bool,

    /// Output format: pretty, compact, json, or ndjson
    #[arg(long, value_enum)]
    pub format: Option<TailFormat>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliOutputFormat {
    Table,
    Json,
    Markdown,
}

#[derive(clap::Args, Debug, Clone)]
pub struct EstimateArgs {
    /// Files or directories to scan (pass `-` to read prompt text from stdin)
    #[arg(value_name = "PATH")]
    pub paths: Vec<PathBuf>,

    /// Inline prompt text (or `-` to read from stdin)
    #[arg(long, value_name = "TEXT")]
    pub prompt: Option<String>,

    /// Target model ID for pricing and 200k tariff cliff evaluation (e.g. claude-sonnet-4-6)
    #[arg(short = 'm', long, value_name = "MODEL")]
    pub model: Option<String>,

    /// Simulated conversation turns (default: 1)
    #[arg(long, default_value = "1", value_name = "N")]
    pub turns: u32,

    /// Estimated output tokens generated per turn (default: 0)
    #[arg(long, default_value = "0", value_name = "N")]
    pub output_tokens: u64,

    /// Prompt cache hit ratio across follow-up turns in 0.0..=1.0 (defaults to 0.0 for 1 turn, 0.80 for multi-turn)
    #[arg(long, value_name = "RATIO")]
    pub cached_ratio: Option<f64>,

    /// Disable auto-discovery of project instruction files (CLAUDE.md, AGENTS.md, etc.)
    #[arg(long)]
    pub no_instructions: bool,

    /// Output format: table, json, or markdown
    #[arg(long, value_enum, conflicts_with_all = ["json", "csv"])]
    pub format: Option<CliOutputFormat>,
}

#[derive(clap::Args, Debug, Clone)]
pub struct ReconcileArgs {
    /// Path to exported provider billing/usage CSV file
    #[arg(value_name = "CSV_PATH")]
    pub csv_path: Option<PathBuf>,

    /// Path to exported provider billing/usage CSV file (alternative to positional path)
    #[arg(
        long = "file",
        alias = "input",
        value_name = "PATH",
        conflicts_with = "csv_path"
    )]
    pub file: Option<PathBuf>,

    /// Billing CSV schema: auto, anthropic, openai, cursor, github, or generic (also accepted via --provider)
    #[arg(long = "schema", alias = "csv-provider", value_enum)]
    pub schema: Option<crate::reconcile::CsvProvider>,

    /// Filter local tracked sources by client name (repeatable; complements -p/--provider)
    #[arg(long = "client", value_name = "CLIENT")]
    pub clients: Vec<String>,

    /// Output format: table, json, or markdown
    #[arg(long, value_enum, conflicts_with = "json")]
    pub format: Option<CliOutputFormat>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ConfigCommands {
    /// Get the effective value of a configuration key
    Get {
        /// Key name (e.g. `timezone`, `budget.weekly`, `bento.enabled`)
        key: String,
    },
    /// Validate and save a configuration key to `config.toml`
    Set {
        /// Key name (e.g. `timezone`, `budget.workdays_only`, `budget.weekly`)
        key: String,
        /// New value (use `unset` to clear optional budget limits)
        value: String,
    },
    /// List all configuration keys and their effective values
    List,
    /// Print the resolved configuration file path
    Path,
}

#[derive(Subcommand, Debug, Clone)]
pub enum McpCommands {
    /// Print ready-to-use MCP client configuration snippet
    Config {
        /// Target client: generic (default), claude-desktop, claude-code, cursor, codex
        #[arg(long, default_value = "generic")]
        client: String,
    },
}

#[derive(Subcommand)]
pub enum SourceCommands {
    /// Open the guided editor for user-defined JSONL sources
    Configure,
    /// Validate a definition and preview discovered records
    Validate {
        /// TOML definition file to validate
        definition: PathBuf,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, DefaultCommand};

    #[test]
    fn cli_parses_tray_flags_and_rejects_conflicts() {
        let cli = Cli::try_parse_from([
            "tokemon",
            "tray",
            "--scope",
            "week",
            "--metric",
            "tokens",
            "--style",
            "traffic-light",
            "--interval",
            "30",
            "--waybar",
            "--no-notifications",
        ])
        .expect("parse tray cli");
        assert!(matches!(
            cli.command,
            Commands::Tray {
                scope: Some(crate::tray::model::TrayScope::Week),
                metric: Some(crate::tray::model::TrayMetric::Tokens),
                style: Some(crate::tray::model::TrayIconStyle::TrafficLight),
                interval: Some(30),
                no_notifications: true,
                once: false,
                waybar: true,
                install_autostart: false,
                uninstall_autostart: false,
                detach: false,
            }
        ));
        assert!(Cli::try_parse_from(["tokemon", "tray", "--once", "--waybar"]).is_err());
        assert!(Cli::try_parse_from([
            "tokemon",
            "tray",
            "--install-autostart",
            "--uninstall-autostart"
        ])
        .is_err());
    }

    #[test]
    fn cli_frequency_falls_back_to_config_default_command() {
        let mut config = Config::default();
        config.default_command = DefaultCommand::Weekly;

        let cli = Cli::try_parse_from(["tokemon", "report"]).expect("parse cli");
        assert_eq!(cli.frequency(&config), Frequency::Weekly);

        let override_cli =
            Cli::try_parse_from(["tokemon", "report", "-f", "monthly"]).expect("parse cli");
        assert_eq!(override_cli.frequency(&config), Frequency::Monthly);
    }

    #[test]
    fn cli_output_format_falls_back_to_config_default_format() {
        let mut config = Config::default();
        config.default_format = "json".to_string();

        let cli = Cli::try_parse_from(["tokemon", "report"]).expect("parse cli");
        assert_eq!(cli.output_format(&config), OutputFormat::Json);

        let csv_cli = Cli::try_parse_from(["tokemon", "report", "--csv"]).expect("parse cli");
        assert_eq!(csv_cli.output_format(&config), OutputFormat::Csv);
    }

    #[test]
    fn cli_parses_unified_status_and_rejects_removed_statusline() {
        let plain = Cli::try_parse_from(["tokemon", "status"]).expect("parse plain status");
        assert!(!plain.json);
        assert!(matches!(
            plain.command,
            Commands::Status {
                burn_rate: false,
                format: None,
                exit_code: false,
                write_state: None,
            }
        ));

        let burn =
            Cli::try_parse_from(["tokemon", "status", "--burn-rate"]).expect("parse --burn-rate");
        assert!(matches!(
            burn.command,
            Commands::Status {
                burn_rate: true,
                format: None,
                exit_code: false,
                write_state: None,
            }
        ));

        let json_cmd =
            Cli::try_parse_from(["tokemon", "status", "--json"]).expect("parse status --json");
        assert!(json_cmd.json);
        assert!(matches!(
            json_cmd.command,
            Commands::Status {
                burn_rate: false,
                format: None,
                exit_code: false,
                write_state: None,
            }
        ));

        let custom = Cli::try_parse_from([
            "tokemon",
            "status",
            "--format",
            "{cost} {tokens}",
            "--exit-code",
            "--write-state",
            "/tmp/tokemon-state.json",
        ])
        .expect("parse status flags");
        match custom.command {
            Commands::Status {
                format,
                exit_code,
                write_state,
                ..
            } => {
                assert_eq!(format.as_deref(), Some("{cost} {tokens}"));
                assert!(exit_code);
                assert_eq!(write_state, Some(PathBuf::from("/tmp/tokemon-state.json")));
            }
            _ => panic!("expected status command"),
        }

        assert!(
            Cli::try_parse_from(["tokemon", "status", "--json", "--format", "{cost}"]).is_err()
        );
        assert!(Cli::try_parse_from(["tokemon", "statusline"]).is_err());
    }

    #[test]
    fn cli_parses_report_doctor_and_discover_flags_and_enforces_conflicts() {
        let rep = Cli::try_parse_from([
            "tokemon",
            "report",
            "--last",
            "7d",
            "--top",
            "5",
            "--hide-zero",
            "--md",
        ])
        .expect("parse report flags");
        match rep.command {
            Commands::Report {
                last,
                top,
                hide_zero,
                md,
                toon,
            } => {
                assert_eq!(last.as_deref(), Some("7d"));
                assert_eq!(top, Some(5));
                assert!(hide_zero);
                assert!(md);
                assert!(!toon);
            }
            _ => panic!("expected report command"),
        }

        let toon_rep = Cli::try_parse_from(["tokemon", "report", "--toon"]).expect("parse --toon");
        assert!(matches!(
            toon_rep.command,
            Commands::Report { toon: true, .. }
        ));

        assert!(Cli::try_parse_from([
            "tokemon",
            "report",
            "--last",
            "7d",
            "--since",
            "2026-01-01"
        ])
        .is_err());
        assert!(Cli::try_parse_from(["tokemon", "report", "--md", "--json"]).is_err());
        assert!(Cli::try_parse_from(["tokemon", "report", "--md", "--csv"]).is_err());
        assert!(Cli::try_parse_from(["tokemon", "report", "--toon", "--md"]).is_err());
        assert!(Cli::try_parse_from(["tokemon", "report", "--toon", "--json"]).is_err());
        assert!(Cli::try_parse_from(["tokemon", "report", "--toon", "--csv"]).is_err());

        let doc = Cli::try_parse_from(["tokemon", "doctor", "--json"]).expect("parse doctor");
        assert!(doc.json);
        assert!(matches!(doc.command, Commands::Doctor));

        let disc = Cli::try_parse_from(["tokemon", "discover", "--json"]).expect("parse discover");
        assert!(disc.json);
        assert!(matches!(disc.command, Commands::Discover));
    }

    #[test]
    fn cli_parses_mcp_server_flags_and_config_subcommand() {
        let server =
            Cli::try_parse_from(["tokemon", "mcp", "--no-watch", "--watch-interval", "15"])
                .expect("parse mcp server");
        match server.command {
            Commands::Mcp {
                command: None,
                no_watch: true,
                watch_interval: 15,
            } => {}
            _ => panic!("unexpected parsed command for mcp flags"),
        }

        let cfg = Cli::try_parse_from(["tokemon", "mcp", "--json", "config", "--client", "codex"])
            .expect("parse mcp config");
        assert!(cfg.json);
        match cfg.command {
            Commands::Mcp {
                command: Some(McpCommands::Config { client }),
                ..
            } => assert_eq!(client, "codex"),
            _ => panic!("unexpected parsed command for mcp config"),
        }
    }

    #[test]
    fn cli_parses_top_sample_flag() {
        let normal = Cli::try_parse_from(["tokemon", "top"]).expect("parse top");
        assert!(matches!(
            normal.command,
            Commands::Top { sample: false, .. }
        ));

        let sample =
            Cli::try_parse_from(["tokemon", "top", "--sample", "--view", "month"]).expect("sample");
        assert!(matches!(
            sample.command,
            Commands::Top {
                sample: true,
                ref view,
                ..
            } if view == "month"
        ));
    }

    #[test]
    fn cli_parses_completions_config_and_archive_subcommands() {
        let comp = Cli::try_parse_from(["tokemon", "completions", "zsh"]).expect("completions");
        assert!(matches!(
            comp.command,
            Commands::Completions {
                shell: clap_complete::Shell::Zsh
            }
        ));

        let bare_cfg = Cli::try_parse_from(["tokemon", "config"]).expect("bare config");
        assert!(matches!(
            bare_cfg.command,
            Commands::Config { command: None }
        ));

        let get_cfg =
            Cli::try_parse_from(["tokemon", "config", "get", "timezone"]).expect("config get");
        assert!(matches!(
            get_cfg.command,
            Commands::Config {
                command: Some(ConfigCommands::Get { ref key })
            } if key == "timezone"
        ));

        let set_cfg =
            Cli::try_parse_from(["tokemon", "config", "set", "budget.workdays_only", "true"])
                .expect("config set");
        assert!(matches!(
            set_cfg.command,
            Commands::Config {
                command: Some(ConfigCommands::Set { ref key, ref value })
            } if key == "budget.workdays_only" && value == "true"
        ));

        let imp = Cli::try_parse_from(["tokemon", "import", "backup.json", "--dry-run"])
            .expect("import dry run");
        assert!(matches!(
            imp.command,
            Commands::Import {
                ref input,
                dry_run: true
            } if input == std::path::Path::new("backup.json")
        ));

        let exp = Cli::try_parse_from(["tokemon", "export", "out.json"]).expect("export");
        assert!(matches!(
            exp.command,
            Commands::Export {
                output: Some(ref path)
            } if path == std::path::Path::new("out.json")
        ));

        let mut cmd = <Cli as clap::CommandFactory>::command();
        let mut buf = Vec::new();
        clap_complete::generate(clap_complete::Shell::Zsh, &mut cmd, "tokemon", &mut buf);
        let script = String::from_utf8(buf).expect("utf8 completion script");
        assert!(script.contains("#compdef tokemon"), "{script}");
    }

    #[test]
    fn cli_parses_currency_and_tail_flags_and_enforces_conflicts() {
        let parsed = Cli::try_parse_from([
            "tokemon",
            "--currency",
            "EUR",
            "--fx-rate",
            "0.9",
            "-p",
            "claude-code",
            "tail",
            "--model",
            "opus",
            "--last",
            "5",
            "--interval",
            "250",
            "--once",
            "--format",
            "compact",
        ])
        .expect("parse tail flags");
        assert_eq!(parsed.currency.as_deref(), Some("EUR"));
        assert_eq!(parsed.fx_rate, Some(0.9));
        assert_eq!(parsed.providers, ["claude-code"]);
        match parsed.command {
            Commands::Tail(args) => {
                assert_eq!(args.model.as_deref(), Some("opus"));
                assert_eq!(args.last, 5);
                assert!(!args.no_backlog);
                assert_eq!(args.interval, 250);
                assert!(args.once);
                assert_eq!(args.format, Some(TailFormat::Compact));
            }
            _ => panic!("expected tail command"),
        }

        let no_backlog =
            Cli::try_parse_from(["tokemon", "tail", "--no-backlog", "--format", "ndjson"])
                .expect("parse tail --no-backlog");
        match no_backlog.command {
            Commands::Tail(args) => {
                assert!(args.no_backlog);
                assert_eq!(args.format, Some(TailFormat::Ndjson));
            }
            _ => panic!("expected tail command"),
        }

        assert!(Cli::try_parse_from(["tokemon", "tail", "--last", "5", "--no-backlog"]).is_err());
    }

    #[test]
    fn cli_parses_estimate_and_reconcile_flags() {
        let est = Cli::try_parse_from([
            "tokemon",
            "estimate",
            "src/",
            "--prompt",
            "review this",
            "--model",
            "claude-sonnet-4-6",
            "--turns",
            "3",
            "--output-tokens",
            "800",
            "--cached-ratio",
            "0.75",
            "--no-instructions",
            "--offline",
            "--format",
            "markdown",
        ])
        .expect("parse estimate");
        assert!(est.offline);
        match est.command {
            Commands::Estimate(args) => {
                assert_eq!(args.paths, vec![PathBuf::from("src/")]);
                assert_eq!(args.prompt.as_deref(), Some("review this"));
                assert_eq!(args.model.as_deref(), Some("claude-sonnet-4-6"));
                assert_eq!(args.turns, 3);
                assert_eq!(args.output_tokens, 800);
                assert_eq!(args.cached_ratio, Some(0.75));
                assert!(args.no_instructions);
                assert_eq!(args.format, Some(CliOutputFormat::Markdown));
            }
            _ => panic!("expected estimate command"),
        }
        assert!(
            Cli::try_parse_from(["tokemon", "estimate", "--json", "--format", "table"]).is_err()
        );

        let rec = Cli::try_parse_from([
            "tokemon",
            "reconcile",
            "--csv",
            "billing.csv",
            "--provider",
            "anthropic",
            "--client",
            "claude-code",
            "--format",
            "json",
            "--offline",
        ])
        .expect("parse reconcile");
        assert!(rec.csv);
        assert!(rec.offline);
        assert_eq!(rec.providers, vec!["anthropic"]);
        match rec.command {
            Commands::Reconcile(args) => {
                assert_eq!(args.csv_path, Some(PathBuf::from("billing.csv")));
                assert_eq!(args.file, None);
                assert_eq!(args.clients, vec!["claude-code"]);
                assert_eq!(args.format, Some(CliOutputFormat::Json));
            }
            _ => panic!("expected reconcile command"),
        }

        let rec_schema = Cli::try_parse_from([
            "tokemon",
            "reconcile",
            "--file",
            "usage.csv",
            "--schema",
            "openai",
            "-p",
            "codex",
        ])
        .expect("parse reconcile with schema");
        assert_eq!(rec_schema.providers, vec!["codex"]);
        match rec_schema.command {
            Commands::Reconcile(args) => {
                assert_eq!(args.file, Some(PathBuf::from("usage.csv")));
                assert_eq!(args.schema, Some(crate::reconcile::CsvProvider::Openai));
            }
            _ => panic!("expected reconcile command"),
        }
        assert!(Cli::try_parse_from(["tokemon", "reconcile", "a.csv", "--file", "b.csv"]).is_err());
    }

    #[test]
    fn cli_parses_quota_and_login_subcommands() {
        let plain = Cli::try_parse_from(["tokemon", "quota"]).expect("parse quota");
        assert!(matches!(plain.command, Commands::Quota { command: None }));

        let status = Cli::try_parse_from(["tokemon", "--json", "quota", "status"])
            .expect("parse quota status");
        assert!(status.json);
        assert!(matches!(
            status.command,
            Commands::Quota {
                command: Some(QuotaCommands::Status)
            }
        ));

        let login =
            Cli::try_parse_from(["tokemon", "quota", "login", "antigravity", "--no-browser"])
                .expect("parse quota login");
        match login.command {
            Commands::Quota {
                command:
                    Some(QuotaCommands::Login {
                        provider,
                        no_browser,
                        status,
                    }),
            } => {
                assert_eq!(provider.as_deref(), Some("antigravity"));
                assert!(no_browser);
                assert!(!status);
            }
            _ => panic!("expected quota login command"),
        }
    }
}
