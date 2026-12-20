use crate::config::{BentoPane, TuiTheme};
use crate::currency;
use crate::quota::QuotaAuthProvider;
use crate::tui::app::Scope;
use crate::update::{SemVer, UpdateOptions};

/// Metadata describing a supported in-app `:` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CommandSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub usage: &'static str,
    pub summary: &'static str,
}

/// Complete registry of in-app `:` commands in display / completion order.
pub(crate) const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "update",
        aliases: &["check-update", "upgrade"],
        usage: ":update [check|apply|dismiss|vX.Y.Z|--prerelease|--force]",
        summary: "Check for, dismiss, or install tokemon updates",
    },
    CommandSpec {
        name: "login",
        aliases: &["auth", "signin"],
        usage: ":login [antigravity|codex|--no-browser|status]",
        summary: "Sign in to subscription quota CLI (e.g. Antigravity)",
    },
    CommandSpec {
        name: "quota",
        aliases: &["limits"],
        usage: ":quota [refresh|login|status|--no-browser]",
        summary: "Focus Quota pane, refresh live limits, or manage login",
    },
    CommandSpec {
        name: "focus",
        aliases: &["pane"],
        usage: ":focus <table|cache|breakdown|quota|pace|velocity|sessions|profile>",
        summary: "Move focus to a specific dashboard pane (or press Tab)",
    },
    CommandSpec {
        name: "layout",
        aliases: &["panes", "arrange"],
        usage: ":layout [edit|stack|reset]",
        summary: "Rearrange, toggle, or stack dashboard panes freely",
    },
    CommandSpec {
        name: "table",
        aliases: &["models"],
        usage: ":table",
        summary: "Focus the main usage table (Models)",
    },
    CommandSpec {
        name: "history",
        aliases: &[],
        usage: ":history",
        summary: "Focus the usage table on the History tab",
    },
    CommandSpec {
        name: "sessions",
        aliases: &[],
        usage: ":sessions",
        summary: "Focus the usage table on the Sessions tab",
    },
    CommandSpec {
        name: "cache",
        aliases: &["mix"],
        usage: ":cache",
        summary: "Focus the Cache & Token Mix pane",
    },
    CommandSpec {
        name: "breakdown",
        aliases: &["clients", "apis"],
        usage: ":breakdown [clients|apis]",
        summary: "Focus the Breakdown pane (Clients or APIs)",
    },
    CommandSpec {
        name: "pace",
        aliases: &["forecast"],
        usage: ":pace",
        summary: "Focus the Pace & Forecast pane",
    },
    CommandSpec {
        name: "velocity",
        aliases: &["chart", "spikes"],
        usage: ":velocity [today|14d]",
        summary: "Focus the Velocity chart pane",
    },
    CommandSpec {
        name: "heatmap",
        aliases: &[],
        usage: ":heatmap [full]",
        summary: "Focus the mini Heatmap pane (or open fullscreen)",
    },
    CommandSpec {
        name: "rhythm",
        aliases: &["24x7"],
        usage: ":rhythm",
        summary: "Focus the 24×7 Rhythm pane",
    },
    CommandSpec {
        name: "profile",
        aliases: &[],
        usage: ":profile [full|hide]",
        summary: "Show and focus the inline 24×7 Activity Profile pane",
    },
    CommandSpec {
        name: "restart",
        aliases: &[],
        usage: ":restart",
        summary: "Restart tokemon to load a newly installed binary",
    },
    CommandSpec {
        name: "refresh",
        aliases: &["reload"],
        usage: ":refresh",
        summary: "Poll local sources and refresh cached usage",
    },
    CommandSpec {
        name: "reparse",
        aliases: &[],
        usage: ":reparse",
        summary: "Clear cached parse stamps and re-parse all sources",
    },
    CommandSpec {
        name: "currency",
        aliases: &["fx"],
        usage: ":currency <CODE> [FX_RATE|auto]",
        summary: "Change display currency (and optional manual FX rate)",
    },
    CommandSpec {
        name: "theme",
        aliases: &[],
        usage: ":theme [dark|light|colorblind]",
        summary: "Switch or cycle TUI color theme preset",
    },
    CommandSpec {
        name: "scope",
        aliases: &["today", "week", "month", "all"],
        usage: ":scope <today|week|month|all>",
        summary: "Switch active date scope",
    },
    CommandSpec {
        name: "view",
        aliases: &[],
        usage: ":view <models|history|sessions|heatmap|spikes|profile>",
        summary: "Switch main table tab or open fullscreen view",
    },
    CommandSpec {
        name: "provider",
        aliases: &["p", "providers"],
        usage: ":provider <name,...|all|clear>",
        summary: "Filter active clients/sources or clear filter",
    },
    CommandSpec {
        name: "export",
        aliases: &[],
        usage: ":export",
        summary: "Export the current view summary to JSON",
    },
    CommandSpec {
        name: "doctor",
        aliases: &[],
        usage: ":doctor",
        summary: "Run `tokemon doctor` diagnostics in terminal",
    },
    CommandSpec {
        name: "discover",
        aliases: &[],
        usage: ":discover",
        summary: "Run `tokemon discover` source scan in terminal",
    },
    CommandSpec {
        name: "budget",
        aliases: &[],
        usage: ":budget",
        summary: "Show `tokemon budget` pacemaker summary in terminal",
    },
    CommandSpec {
        name: "settings",
        aliases: &["config"],
        usage: ":settings",
        summary: "Open interactive settings overlay",
    },
    CommandSpec {
        name: "help",
        aliases: &["h", "?"],
        usage: ":help [command]",
        summary: "Show keyboard & command help or inspect one command",
    },
    CommandSpec {
        name: "quit",
        aliases: &["q", "exit"],
        usage: ":quit",
        summary: "Exit tokemon",
    },
];

/// Target view selected by `:view`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewTarget {
    Models,
    History,
    Sessions,
    Heatmap,
    Spikes,
    Profile,
}

/// External action requiring the TUI event loop / terminal to suspend or exit.
#[derive(Debug, Clone)]
pub(crate) enum ExternalAction {
    RunUpdate(UpdateOptions),
    RunCliSubcommand(Vec<String>),
    Restart,
}

/// Parsed in-app `:` command ready for execution by `App`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ParsedCommand {
    UpdateApply {
        version: Option<String>,
        prerelease: bool,
        force: bool,
    },
    UpdateCheck,
    UpdateDismiss,
    QuotaLogin {
        provider: Option<QuotaAuthProvider>,
        no_browser: bool,
    },
    QuotaStatus,
    QuotaRefresh,
    ShowQuotaTab,
    FocusPane(BentoPane),
    LayoutEdit,
    LayoutStackAll,
    LayoutReset,
    FocusBreakdown(Option<crate::config::BreakdownMode>),
    FocusVelocity(Option<crate::config::VelocityMode>),
    FocusHeatmap {
        fullscreen: bool,
    },
    FocusRhythm,
    FocusProfile {
        fullscreen: bool,
        hide: bool,
    },
    Restart,
    Refresh,
    Reparse,
    Currency {
        code: String,
        fx_rate: Option<f64>,
    },
    Theme(Option<TuiTheme>),
    Scope(Scope),
    View(ViewTarget),
    Provider(Vec<String>),
    Export,
    Doctor,
    Discover,
    Budget,
    Settings,
    Help(Option<String>),
    Quit,
}

const SCOPE_ARGS: &[&str] = &["today", "week", "month", "all"];
const VIEW_ARGS: &[&str] = &[
    "models", "history", "sessions", "heatmap", "spikes", "profile",
];
const THEME_ARGS: &[&str] = &["dark", "light", "colorblind"];
const UPDATE_ARGS: &[&str] = &["check", "apply", "dismiss", "--prerelease", "--force"];
const LOGIN_ARGS: &[&str] = &["antigravity", "codex", "--no-browser", "status"];
const QUOTA_ARGS: &[&str] = &["refresh", "login", "status", "--no-browser"];
const PANE_ARGS: &[&str] = &[
    "table",
    "cache",
    "breakdown",
    "quota",
    "pace",
    "velocity",
    "sessions",
    "profile",
];
const LAYOUT_ARGS: &[&str] = &["edit", "stack", "reset"];
const BREAKDOWN_ARGS: &[&str] = &["clients", "apis"];
const VELOCITY_ARGS: &[&str] = &["today", "14d"];
const PROFILE_ARGS: &[&str] = &["full", "hide"];

/// Find a command spec by canonical name or alias (case-insensitive).
#[must_use]
pub(crate) fn find_spec(token: &str) -> Option<&'static CommandSpec> {
    let clean = token.trim().trim_start_matches(':').to_ascii_lowercase();
    COMMANDS
        .iter()
        .find(|spec| spec.name == clean || spec.aliases.iter().any(|alias| *alias == clean))
}

/// Parse user command-bar input (with or without a leading `:`) into a [`ParsedCommand`].
pub(crate) fn parse_command(input: &str) -> Result<ParsedCommand, String> {
    let trimmed = input.trim().trim_start_matches(':').trim();
    if trimmed.is_empty() {
        return Err("Enter a command (e.g. :update, :currency EUR, :doctor, :help)".to_string());
    }

    let mut parts = trimmed.split_whitespace();
    let cmd_raw = parts.next().unwrap_or("");
    let cmd = cmd_raw.to_ascii_lowercase();
    let rest: Vec<&str> = parts.collect();

    match cmd.as_str() {
        "update" | "upgrade" => parse_update_args(&rest),
        "check-update" => {
            if rest.is_empty() {
                Ok(ParsedCommand::UpdateCheck)
            } else {
                Err("Usage: :check-update (takes no arguments)".to_string())
            }
        }
        "login" | "auth" | "signin" => parse_login_args(&rest),
        "quota" | "limits" => parse_quota_args(&rest),
        "focus" | "pane" => parse_focus_args(&rest),
        "layout" | "panes" | "arrange" => parse_layout_args(&rest),
        "table" | "models" => {
            expect_no_args(":table", &rest, ParsedCommand::View(ViewTarget::Models))
        }
        "history" => expect_no_args(":history", &rest, ParsedCommand::View(ViewTarget::History)),
        "sessions" => expect_no_args(
            ":sessions",
            &rest,
            ParsedCommand::View(ViewTarget::Sessions),
        ),
        "cache" | "mix" => expect_no_args(
            ":cache",
            &rest,
            ParsedCommand::FocusPane(BentoPane::CacheMix),
        ),
        "clients" => expect_no_args(
            ":clients",
            &rest,
            ParsedCommand::FocusBreakdown(Some(crate::config::BreakdownMode::Clients)),
        ),
        "apis" => expect_no_args(
            ":apis",
            &rest,
            ParsedCommand::FocusBreakdown(Some(crate::config::BreakdownMode::ApiProviders)),
        ),
        "breakdown" => parse_breakdown_args(&rest),
        "pace" | "forecast" => {
            expect_no_args(":pace", &rest, ParsedCommand::FocusPane(BentoPane::Pace))
        }
        "velocity" | "chart" | "spikes" => parse_velocity_args(&rest),
        "heatmap" => parse_heatmap_args(&rest),
        "rhythm" | "24x7" => expect_no_args(":rhythm", &rest, ParsedCommand::FocusRhythm),
        "profile" => parse_profile_args(&rest),
        "restart" => expect_no_args(":restart", &rest, ParsedCommand::Restart),
        "refresh" | "reload" => expect_no_args(":refresh", &rest, ParsedCommand::Refresh),
        "reparse" => expect_no_args(":reparse", &rest, ParsedCommand::Reparse),
        "currency" | "fx" => parse_currency_args(&rest),
        "theme" => parse_theme_args(&rest),
        "scope" => parse_scope_args(&rest),
        "today" | "t" => expect_no_args(":today", &rest, ParsedCommand::Scope(Scope::Today)),
        "week" | "w" => expect_no_args(":week", &rest, ParsedCommand::Scope(Scope::Week)),
        "month" | "m" => expect_no_args(":month", &rest, ParsedCommand::Scope(Scope::Month)),
        "all" | "all-time" | "alltime" => {
            expect_no_args(":all", &rest, ParsedCommand::Scope(Scope::AllTime))
        }
        "view" => parse_view_args(&rest),
        "provider" | "providers" | "p" => Ok(parse_provider_args(&rest)),
        "export" => expect_no_args(":export", &rest, ParsedCommand::Export),
        "doctor" => expect_no_args(":doctor", &rest, ParsedCommand::Doctor),
        "discover" => expect_no_args(":discover", &rest, ParsedCommand::Discover),
        "budget" => expect_no_args(":budget", &rest, ParsedCommand::Budget),
        "settings" | "config" => expect_no_args(":settings", &rest, ParsedCommand::Settings),
        "help" | "h" | "?" => parse_help_args(&rest),
        "quit" | "q" | "exit" => expect_no_args(":quit", &rest, ParsedCommand::Quit),
        other => Err(format!("Unknown command ':{other}' (try :help)")),
    }
}

fn expect_no_args(name: &str, rest: &[&str], cmd: ParsedCommand) -> Result<ParsedCommand, String> {
    if rest.is_empty() {
        Ok(cmd)
    } else {
        Err(format!("Usage: {name}"))
    }
}

fn parse_login_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    let mut provider: Option<QuotaAuthProvider> = None;
    let mut no_browser = false;
    let mut status = false;

    for &raw in rest {
        match raw.to_ascii_lowercase().as_str() {
            "--no-browser" => no_browser = true,
            "status" | "--status" => status = true,
            other => {
                if provider.is_some() {
                    return Err(
                        "Specify at most one provider for :login (antigravity or codex)"
                            .to_string(),
                    );
                }
                provider = Some(other.parse::<QuotaAuthProvider>()?);
            }
        }
    }

    if status {
        if no_browser {
            return Err(":login status cannot be combined with --no-browser".to_string());
        }
        return Ok(ParsedCommand::QuotaStatus);
    }

    Ok(ParsedCommand::QuotaLogin {
        provider,
        no_browser,
    })
}

fn parse_quota_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    let Some((&first, tail)) = rest.split_first() else {
        return Ok(ParsedCommand::ShowQuotaTab);
    };
    match first.to_ascii_lowercase().as_str() {
        "login" | "auth" | "signin" => parse_login_args(tail),
        "refresh" | "reload" => {
            if tail.is_empty() {
                Ok(ParsedCommand::QuotaRefresh)
            } else {
                Err("Usage: :quota refresh".to_string())
            }
        }
        "status" | "--status" => {
            if tail.is_empty() {
                Ok(ParsedCommand::QuotaStatus)
            } else {
                Err("Usage: :quota status".to_string())
            }
        }
        _ => parse_login_args(rest),
    }
}

fn parse_focus_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    if rest.len() != 1 {
        return Err(
            "Usage: :focus <table|cache|breakdown|quota|pace|velocity|sessions|profile>"
                .to_string(),
        );
    }
    rest[0]
        .parse::<BentoPane>()
        .map(ParsedCommand::FocusPane)
        .map_err(str::to_string)
}

fn parse_layout_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    match rest {
        [] | ["edit"] => Ok(ParsedCommand::LayoutEdit),
        [arg] => match arg.to_ascii_lowercase().as_str() {
            "edit" | "open" => Ok(ParsedCommand::LayoutEdit),
            "stack" | "full" | "vertical" => Ok(ParsedCommand::LayoutStackAll),
            "reset" | "default" => Ok(ParsedCommand::LayoutReset),
            other => Err(format!(
                "Unknown :layout argument '{other}'. Expected edit, stack, or reset"
            )),
        },
        _ => Err("Usage: :layout [edit|stack|reset]".to_string()),
    }
}

fn parse_breakdown_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    match rest {
        [] => Ok(ParsedCommand::FocusBreakdown(None)),
        [arg] => match arg.to_ascii_lowercase().as_str() {
            "clients" => Ok(ParsedCommand::FocusBreakdown(Some(
                crate::config::BreakdownMode::Clients,
            ))),
            "apis" | "api" | "api_providers" => Ok(ParsedCommand::FocusBreakdown(Some(
                crate::config::BreakdownMode::ApiProviders,
            ))),
            _ => Err("Usage: :breakdown [clients|apis]".to_string()),
        },
        _ => Err("Usage: :breakdown [clients|apis]".to_string()),
    }
}

fn parse_velocity_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    match rest {
        [] => Ok(ParsedCommand::FocusVelocity(None)),
        [arg] => match arg.to_ascii_lowercase().as_str() {
            "today" => Ok(ParsedCommand::FocusVelocity(Some(
                crate::config::VelocityMode::Today,
            ))),
            "14d" | "trend" | "daily" => Ok(ParsedCommand::FocusVelocity(Some(
                crate::config::VelocityMode::Daily14d,
            ))),
            _ => Err("Usage: :velocity [today|14d]".to_string()),
        },
        _ => Err("Usage: :velocity [today|14d]".to_string()),
    }
}

fn parse_heatmap_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    match rest {
        [] => Ok(ParsedCommand::FocusHeatmap { fullscreen: false }),
        [arg] if arg.eq_ignore_ascii_case("full") => {
            Ok(ParsedCommand::FocusHeatmap { fullscreen: true })
        }
        _ => Err("Usage: :heatmap [full]".to_string()),
    }
}

fn parse_profile_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    match rest {
        [] => Ok(ParsedCommand::FocusProfile {
            fullscreen: false,
            hide: false,
        }),
        [arg] if arg.eq_ignore_ascii_case("full") => Ok(ParsedCommand::FocusProfile {
            fullscreen: true,
            hide: false,
        }),
        [arg] if arg.eq_ignore_ascii_case("hide") || arg.eq_ignore_ascii_case("off") => {
            Ok(ParsedCommand::FocusProfile {
                fullscreen: false,
                hide: true,
            })
        }
        _ => Err("Usage: :profile [full|hide]".to_string()),
    }
}

fn parse_update_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    let mut check = false;
    let mut apply = false;
    let mut dismiss = false;
    let mut prerelease = false;
    let mut force = false;
    let mut version: Option<String> = None;

    for raw in rest {
        let lower = raw.to_ascii_lowercase();
        match lower.as_str() {
            "check" | "--check" => check = true,
            "apply" | "install" => apply = true,
            "dismiss" | "hide" => dismiss = true,
            "--prerelease" | "--pre" => prerelease = true,
            "--force" | "-f" => force = true,
            _ => {
                if SemVer::parse(raw).is_some() {
                    if version.is_some() {
                        return Err("Specify at most one version tag for :update".to_string());
                    }
                    version = Some((*raw).to_string());
                } else {
                    return Err(format!(
                        "Unknown :update argument '{raw}'. Expected check, apply, dismiss, --prerelease, --force, or vX.Y.Z"
                    ));
                }
            }
        }
    }

    if dismiss {
        if check || apply || prerelease || force || version.is_some() {
            return Err(":update dismiss cannot be combined with other options".to_string());
        }
        return Ok(ParsedCommand::UpdateDismiss);
    }

    if check {
        if apply || prerelease || force || version.is_some() {
            return Err(":update check cannot be combined with install options".to_string());
        }
        return Ok(ParsedCommand::UpdateCheck);
    }

    Ok(ParsedCommand::UpdateApply {
        version,
        prerelease,
        force,
    })
}

fn parse_currency_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    if rest.is_empty() || rest.len() > 2 {
        return Err("Usage: :currency <CODE> [FX_RATE|auto]".to_string());
    }
    let code = currency::parse_currency_code(rest[0]).map_err(|e| e.to_string())?;
    let fx_rate = if rest.len() == 2 {
        let rate_raw = rest[1].trim();
        if matches!(
            rate_raw.to_ascii_lowercase().as_str(),
            "auto" | "none" | "unset"
        ) {
            None
        } else {
            let parsed = rate_raw.parse::<f64>().map_err(|_| {
                format!("Invalid FX rate '{rate_raw}': expected positive number or auto")
            })?;
            if !parsed.is_finite() || parsed <= 0.0 {
                return Err(format!(
                    "Invalid FX rate '{rate_raw}': must be a positive finite number"
                ));
            }
            Some(parsed)
        }
    } else {
        None
    };

    Ok(ParsedCommand::Currency { code, fx_rate })
}

fn parse_theme_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    if rest.is_empty() {
        return Ok(ParsedCommand::Theme(None));
    }
    if rest.len() > 1 {
        return Err("Usage: :theme [dark|light|colorblind]".to_string());
    }
    let theme = match rest[0].to_ascii_lowercase().as_str() {
        "dark" => TuiTheme::Dark,
        "light" => TuiTheme::Light,
        "colorblind" => TuiTheme::Colorblind,
        other => {
            return Err(format!(
                "Unknown theme '{other}': expected dark, light, or colorblind"
            ))
        }
    };
    Ok(ParsedCommand::Theme(Some(theme)))
}

fn parse_scope_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    if rest.len() != 1 {
        return Err("Usage: :scope <today|week|month|all>".to_string());
    }
    let scope = match rest[0].to_ascii_lowercase().as_str() {
        "today" | "t" => Scope::Today,
        "week" | "w" => Scope::Week,
        "month" | "m" => Scope::Month,
        "all" | "all-time" | "alltime" | "a" => Scope::AllTime,
        other => {
            return Err(format!(
                "Unknown scope '{other}': expected today, week, month, or all"
            ))
        }
    };
    Ok(ParsedCommand::Scope(scope))
}

fn parse_view_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    if rest.len() != 1 {
        return Err("Usage: :view <models|history|sessions|heatmap|spikes|profile>".to_string());
    }
    let target = match rest[0].to_ascii_lowercase().as_str() {
        "models" | "model" => ViewTarget::Models,
        "history" | "h" => ViewTarget::History,
        "sessions" | "session" | "e" => ViewTarget::Sessions,
        "heatmap" | "calendar" | "c" => ViewTarget::Heatmap,
        "spikes" | "spike" | "velocity" | "v" => ViewTarget::Spikes,
        "profile" | "24x7" | "i" => ViewTarget::Profile,
        other => {
            return Err(format!(
                "Unknown view '{other}': expected models, history, sessions, heatmap, spikes, or profile"
            ))
        }
    };
    Ok(ParsedCommand::View(target))
}

fn parse_provider_args(rest: &[&str]) -> ParsedCommand {
    if rest.is_empty() {
        return ParsedCommand::Provider(Vec::new());
    }
    let joined = rest.join(" ");
    let mut providers = Vec::new();
    for piece in joined.split([',', ' ']) {
        let trimmed = piece.trim();
        if trimmed.is_empty() {
            continue;
        }
        if matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "all" | "clear" | "reset" | "*"
        ) {
            return ParsedCommand::Provider(Vec::new());
        }
        providers.push(trimmed.to_string());
    }
    ParsedCommand::Provider(providers)
}

fn parse_help_args(rest: &[&str]) -> Result<ParsedCommand, String> {
    if rest.is_empty() {
        return Ok(ParsedCommand::Help(None));
    }
    if rest.len() > 1 {
        return Err("Usage: :help [command]".to_string());
    }
    Ok(ParsedCommand::Help(Some(
        rest[0].trim_start_matches(':').to_string(),
    )))
}

/// Suggest an inline ghost completion suffix `(ghost_suffix, description)` for `input`.
#[must_use]
pub(crate) fn autocomplete_hint(input: &str) -> Option<(String, &'static str)> {
    let trimmed_start = input.trim_start();
    if trimmed_start.is_empty() {
        return Some((
            String::new(),
            "type update, login, restart, currency, theme, scope, view, doctor, help · Tab",
        ));
    }

    if let Some((cmd_part, arg_part)) = split_cmd_and_arg(trimmed_start) {
        let cmd_lower = cmd_part.to_ascii_lowercase();
        let spec = find_spec(&cmd_lower)?;
        if arg_part.is_empty() {
            return Some((String::new(), spec.usage));
        }
        let candidates = arg_candidates(spec.name);
        let arg_lower = arg_part.to_ascii_lowercase();
        if let Some(matched) = candidates.iter().find(|c| c.starts_with(&arg_lower)) {
            let suffix = matched.get(arg_lower.len()..).unwrap_or("").to_string();
            return Some((suffix, spec.summary));
        }
        return Some((String::new(), spec.usage));
    }

    let lower = trimmed_start.to_ascii_lowercase();
    if let Some(exact) = COMMANDS.iter().find(|spec| spec.name == lower) {
        return Some((String::new(), exact.summary));
    }
    if let Some(spec) = COMMANDS
        .iter()
        .find(|spec| spec.name.starts_with(&lower))
        .or_else(|| {
            COMMANDS
                .iter()
                .find(|spec| spec.aliases.iter().any(|a| a.starts_with(&lower)))
        })
    {
        if spec.name.starts_with(&lower) {
            let suffix = spec.name.get(lower.len()..).unwrap_or("").to_string();
            return Some((suffix, spec.summary));
        }
        if let Some(alias) = spec.aliases.iter().find(|a| a.starts_with(&lower)) {
            let suffix = alias.get(lower.len()..).unwrap_or("").to_string();
            return Some((suffix, spec.summary));
        }
    }
    None
}

/// Apply Tab completion to `input`, returning updated command buffer text when matched.
#[must_use]
pub(crate) fn complete_input(input: &str) -> Option<String> {
    let trimmed = input.trim_start();
    if trimmed.is_empty() {
        return Some("update".to_string());
    }

    if let Some((cmd_part, arg_part)) = split_cmd_and_arg(trimmed) {
        let spec = find_spec(cmd_part)?;
        let candidates = arg_candidates(spec.name);
        if candidates.is_empty() {
            return None;
        }
        let arg_lower = arg_part.to_ascii_lowercase();
        let next = if arg_lower.is_empty() {
            candidates[0]
        } else if let Some(pos) = candidates.iter().position(|c| *c == arg_lower) {
            candidates[(pos + 1) % candidates.len()]
        } else {
            candidates.iter().find(|c| c.starts_with(&arg_lower))?
        };
        return Some(format!("{cmd_part} {next}"));
    }

    let lower = trimmed.to_ascii_lowercase();
    if let Some(exact) = find_spec(&lower) {
        let candidates = arg_candidates(exact.name);
        if let Some(first) = candidates.first() {
            if trimmed == exact.name {
                return Some(format!("{} {first}", exact.name));
            }
        }
        return Some(exact.name.to_string());
    }

    let spec = COMMANDS
        .iter()
        .find(|spec| spec.name.starts_with(&lower))
        .or_else(|| {
            COMMANDS
                .iter()
                .find(|spec| spec.aliases.iter().any(|a| a.starts_with(&lower)))
        })?;
    Some(spec.name.to_string())
}

fn split_cmd_and_arg(trimmed: &str) -> Option<(&str, &str)> {
    let space_idx = trimmed.find(char::is_whitespace)?;
    let cmd = &trimmed[..space_idx];
    let rest = trimmed[space_idx..].trim_start();
    Some((cmd, rest))
}

#[must_use]
fn arg_candidates(canonical: &str) -> &'static [&'static str] {
    match canonical {
        "update" => UPDATE_ARGS,
        "login" => LOGIN_ARGS,
        "quota" => QUOTA_ARGS,
        "focus" => PANE_ARGS,
        "layout" => LAYOUT_ARGS,
        "breakdown" => BREAKDOWN_ARGS,
        "velocity" => VELOCITY_ARGS,
        "profile" => PROFILE_ARGS,
        "scope" => SCOPE_ARGS,
        "view" => VIEW_ARGS,
        "theme" => THEME_ARGS,
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_update_variants_and_rejects_conflicts() {
        assert_eq!(
            parse_command("update").unwrap(),
            ParsedCommand::UpdateApply {
                version: None,
                prerelease: false,
                force: false
            }
        );
        assert_eq!(
            parse_command(":update apply --prerelease --force v1.2.3").unwrap(),
            ParsedCommand::UpdateApply {
                version: Some("v1.2.3".to_string()),
                prerelease: true,
                force: true,
            }
        );
        assert_eq!(
            parse_command("update check").unwrap(),
            ParsedCommand::UpdateCheck
        );
        assert_eq!(
            parse_command("check-update").unwrap(),
            ParsedCommand::UpdateCheck
        );
        assert_eq!(
            parse_command("update dismiss").unwrap(),
            ParsedCommand::UpdateDismiss
        );
        assert!(parse_command("update bogus").is_err());
        assert!(parse_command("update check --force").is_err());
        assert!(parse_command("update dismiss check").is_err());
    }

    #[test]
    fn parses_currency_scope_view_theme_provider_and_cli_commands() {
        assert_eq!(
            parse_command("currency eur 0.92").unwrap(),
            ParsedCommand::Currency {
                code: "EUR".to_string(),
                fx_rate: Some(0.92),
            }
        );
        assert_eq!(
            parse_command("fx gbp auto").unwrap(),
            ParsedCommand::Currency {
                code: "GBP".to_string(),
                fx_rate: None,
            }
        );
        assert!(parse_command("currency INVALID").is_err());
        assert!(parse_command("currency 123").is_err());
        assert!(parse_command("currency EUR -1").is_err());

        assert_eq!(
            parse_command("week").unwrap(),
            ParsedCommand::Scope(Scope::Week)
        );
        assert_eq!(
            parse_command("scope all-time").unwrap(),
            ParsedCommand::Scope(Scope::AllTime)
        );
        assert_eq!(
            parse_command("view heatmap").unwrap(),
            ParsedCommand::View(ViewTarget::Heatmap)
        );
        assert_eq!(
            parse_command("view profile").unwrap(),
            ParsedCommand::View(ViewTarget::Profile)
        );
        assert_eq!(
            parse_command("theme colorblind").unwrap(),
            ParsedCommand::Theme(Some(TuiTheme::Colorblind))
        );
        assert_eq!(parse_command("theme").unwrap(), ParsedCommand::Theme(None));
        assert_eq!(
            parse_command("p claude-code, codex").unwrap(),
            ParsedCommand::Provider(vec!["claude-code".to_string(), "codex".to_string()])
        );
        assert_eq!(
            parse_command("provider all").unwrap(),
            ParsedCommand::Provider(Vec::new())
        );
        assert_eq!(parse_command("doctor").unwrap(), ParsedCommand::Doctor);
        assert_eq!(parse_command("discover").unwrap(), ParsedCommand::Discover);
        assert_eq!(parse_command("budget").unwrap(), ParsedCommand::Budget);
        assert_eq!(parse_command("restart").unwrap(), ParsedCommand::Restart);
        assert_eq!(parse_command("q").unwrap(), ParsedCommand::Quit);
    }

    #[test]
    fn autocomplete_and_tab_completion_work_for_commands_and_subargs() {
        let (ghost, summary) = autocomplete_hint("up").expect("hint for up");
        assert_eq!(ghost, "date");
        assert!(summary.contains("update"));

        assert_eq!(complete_input("up"), Some("update".to_string()));
        assert_eq!(complete_input("update c"), Some("update check".to_string()));
        assert_eq!(complete_input("scope w"), Some("scope week".to_string()));
        assert_eq!(complete_input("view h"), Some("view history".to_string()));
        assert_eq!(complete_input("view he"), Some("view heatmap".to_string()));
        assert_eq!(complete_input("theme "), Some("theme dark".to_string()));
        assert_eq!(
            complete_input("theme dark"),
            Some("theme light".to_string())
        );
        assert_eq!(complete_input("lo"), Some("login".to_string()));
        assert_eq!(
            complete_input("login a"),
            Some("login antigravity".to_string())
        );
    }

    #[test]
    fn parses_login_and_quota_commands() {
        assert_eq!(
            parse_command(":login").unwrap(),
            ParsedCommand::QuotaLogin {
                provider: None,
                no_browser: false,
            }
        );
        assert_eq!(
            parse_command("auth agy --no-browser").unwrap(),
            ParsedCommand::QuotaLogin {
                provider: Some(QuotaAuthProvider::Antigravity),
                no_browser: true,
            }
        );
        assert_eq!(
            parse_command("login status").unwrap(),
            ParsedCommand::QuotaStatus
        );
        assert_eq!(parse_command("quota").unwrap(), ParsedCommand::ShowQuotaTab);
        assert_eq!(
            parse_command("quota login codex").unwrap(),
            ParsedCommand::QuotaLogin {
                provider: Some(QuotaAuthProvider::Codex),
                no_browser: false,
            }
        );
        assert_eq!(
            parse_command("quota status").unwrap(),
            ParsedCommand::QuotaStatus
        );
        assert!(parse_command("login antigravity codex").is_err());
        assert!(parse_command("login status --no-browser").is_err());
        assert_eq!(
            parse_command("quota refresh").unwrap(),
            ParsedCommand::QuotaRefresh
        );
        assert_eq!(
            parse_command("focus quota").unwrap(),
            ParsedCommand::FocusPane(BentoPane::Quota)
        );
        assert_eq!(
            parse_command("cache").unwrap(),
            ParsedCommand::FocusPane(BentoPane::CacheMix)
        );
        assert_eq!(
            parse_command("pace").unwrap(),
            ParsedCommand::FocusPane(BentoPane::Pace)
        );
        assert_eq!(
            parse_command("breakdown apis").unwrap(),
            ParsedCommand::FocusBreakdown(Some(crate::config::BreakdownMode::ApiProviders))
        );
        assert_eq!(
            parse_command("velocity 14d").unwrap(),
            ParsedCommand::FocusVelocity(Some(crate::config::VelocityMode::Daily14d))
        );
        assert_eq!(
            parse_command("heatmap").unwrap(),
            ParsedCommand::FocusHeatmap { fullscreen: false }
        );
        assert_eq!(
            parse_command("heatmap full").unwrap(),
            ParsedCommand::FocusHeatmap { fullscreen: true }
        );
        assert_eq!(parse_command("rhythm").unwrap(), ParsedCommand::FocusRhythm);
        assert_eq!(
            parse_command("profile").unwrap(),
            ParsedCommand::FocusProfile {
                fullscreen: false,
                hide: false,
            }
        );
        assert_eq!(
            parse_command("layout stack").unwrap(),
            ParsedCommand::LayoutStackAll
        );
        assert_eq!(
            parse_command("layout reset").unwrap(),
            ParsedCommand::LayoutReset
        );
        assert_eq!(complete_input("fo"), Some("focus".to_string()));
        assert_eq!(complete_input("focus q"), Some("focus quota".to_string()));
    }
}
