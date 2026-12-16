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
    /// Open the interactive configuration editor
    Config,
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
}
