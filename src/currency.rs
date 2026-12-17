//! Multi-currency display metadata, FX rate caching, and formatting helpers.
//!
//! All internal accounting, JSON/CSV/TOON exports, MCP payloads, and IPC remain
//! canonical USD. This module converts and formats values strictly for human display.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io::Read as _;
use std::path::Path;
#[cfg(not(test))]
use std::sync::OnceLock;
use std::sync::RwLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::paths;

const FX_CACHE_FILENAME: &str = "fx_rates.json";
const FX_CACHE_TTL_SECS: i64 = 24 * 60 * 60;
const FX_API_URL: &str = "https://open.er-api.com/v6/latest/USD";
const MAX_FX_RESPONSE_BYTES: u64 = 256 * 1024;
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(4);
const HTTP_TOTAL_TIMEOUT: Duration = Duration::from_secs(5);

/// ISO 4217 currencies with zero decimal places in standard display.
const ZERO_DECIMAL_CODES: &[&str] = &[
    "BIF", "CLP", "DJF", "GNF", "ISK", "JPY", "KMF", "KRW", "PYG", "RWF", "UGX", "VND", "VUV",
    "XAF", "XOF", "XPF",
];

/// Static metadata for a built-in display currency.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurrencyMeta {
    pub code: &'static str,
    pub symbol: &'static str,
    pub decimals: u8,
    pub fallback_rate: f64,
    pub name: &'static str,
}

/// Resolved currency configuration used for display conversion and formatting.
#[derive(Debug, Clone, PartialEq)]
pub struct CurrencySpec {
    pub code: String,
    pub symbol: String,
    pub decimals: u8,
    pub rate_per_usd: f64,
}

impl CurrencySpec {
    /// Canonical US Dollar display specification (`1.0`).
    #[must_use]
    pub fn usd() -> Self {
        Self {
            code: "USD".to_string(),
            symbol: "$".to_string(),
            decimals: 2,
            rate_per_usd: 1.0,
        }
    }

    /// Display prefix inserted before numbers.
    ///
    /// Adds a separating space after alphabetic symbols (e.g. `"CHF "` or `"XYZ "`),
    /// while glyph symbols remain flush (`"$"`, `"€"`, `"CA$"`).
    #[must_use]
    pub fn prefix(&self) -> Cow<'_, str> {
        if self
            .symbol
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphabetic())
        {
            Cow::Owned(format!("{} ", self.symbol))
        } else {
            Cow::Borrowed(&self.symbol)
        }
    }
}

impl Default for CurrencySpec {
    fn default() -> Self {
        Self::usd()
    }
}

/// Built-in currency table with symbols, decimal precision, and offline fallback rates.
pub const BUILTIN_CURRENCIES: &[CurrencyMeta] = &[
    CurrencyMeta {
        code: "USD",
        symbol: "$",
        decimals: 2,
        fallback_rate: 1.0,
        name: "US Dollar",
    },
    CurrencyMeta {
        code: "EUR",
        symbol: "€",
        decimals: 2,
        fallback_rate: 0.92,
        name: "Euro",
    },
    CurrencyMeta {
        code: "GBP",
        symbol: "£",
        decimals: 2,
        fallback_rate: 0.79,
        name: "British Pound",
    },
    CurrencyMeta {
        code: "JPY",
        symbol: "¥",
        decimals: 0,
        fallback_rate: 150.0,
        name: "Japanese Yen",
    },
    CurrencyMeta {
        code: "CHF",
        symbol: "CHF",
        decimals: 2,
        fallback_rate: 0.88,
        name: "Swiss Franc",
    },
    CurrencyMeta {
        code: "CAD",
        symbol: "CA$",
        decimals: 2,
        fallback_rate: 1.36,
        name: "Canadian Dollar",
    },
    CurrencyMeta {
        code: "AUD",
        symbol: "A$",
        decimals: 2,
        fallback_rate: 1.53,
        name: "Australian Dollar",
    },
    CurrencyMeta {
        code: "INR",
        symbol: "₹",
        decimals: 2,
        fallback_rate: 84.0,
        name: "Indian Rupee",
    },
    CurrencyMeta {
        code: "CNY",
        symbol: "CN¥",
        decimals: 2,
        fallback_rate: 7.25,
        name: "Chinese Yuan",
    },
    CurrencyMeta {
        code: "KRW",
        symbol: "₩",
        decimals: 0,
        fallback_rate: 1360.0,
        name: "South Korean Won",
    },
    CurrencyMeta {
        code: "SGD",
        symbol: "S$",
        decimals: 2,
        fallback_rate: 1.34,
        name: "Singapore Dollar",
    },
    CurrencyMeta {
        code: "HKD",
        symbol: "HK$",
        decimals: 2,
        fallback_rate: 7.80,
        name: "Hong Kong Dollar",
    },
    CurrencyMeta {
        code: "NZD",
        symbol: "NZ$",
        decimals: 2,
        fallback_rate: 1.65,
        name: "New Zealand Dollar",
    },
    CurrencyMeta {
        code: "SEK",
        symbol: "SEK",
        decimals: 2,
        fallback_rate: 10.50,
        name: "Swedish Krona",
    },
    CurrencyMeta {
        code: "NOK",
        symbol: "NOK",
        decimals: 2,
        fallback_rate: 10.70,
        name: "Norwegian Krone",
    },
    CurrencyMeta {
        code: "DKK",
        symbol: "DKK",
        decimals: 2,
        fallback_rate: 6.86,
        name: "Danish Krone",
    },
    CurrencyMeta {
        code: "PLN",
        symbol: "PLN",
        decimals: 2,
        fallback_rate: 4.00,
        name: "Polish Zloty",
    },
    CurrencyMeta {
        code: "BRL",
        symbol: "R$",
        decimals: 2,
        fallback_rate: 5.05,
        name: "Brazilian Real",
    },
    CurrencyMeta {
        code: "MXN",
        symbol: "MX$",
        decimals: 2,
        fallback_rate: 17.20,
        name: "Mexican Peso",
    },
    CurrencyMeta {
        code: "TWD",
        symbol: "NT$",
        decimals: 2,
        fallback_rate: 32.00,
        name: "New Taiwan Dollar",
    },
    CurrencyMeta {
        code: "ILS",
        symbol: "₪",
        decimals: 2,
        fallback_rate: 3.70,
        name: "Israeli Shekel",
    },
    CurrencyMeta {
        code: "TRY",
        symbol: "₺",
        decimals: 2,
        fallback_rate: 34.00,
        name: "Turkish Lira",
    },
    CurrencyMeta {
        code: "ZAR",
        symbol: "ZAR",
        decimals: 2,
        fallback_rate: 18.20,
        name: "South African Rand",
    },
    CurrencyMeta {
        code: "THB",
        symbol: "฿",
        decimals: 2,
        fallback_rate: 35.00,
        name: "Thai Baht",
    },
    CurrencyMeta {
        code: "VND",
        symbol: "₫",
        decimals: 0,
        fallback_rate: 25_000.0,
        name: "Vietnamese Dong",
    },
];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FxCacheFile {
    fetched_at_unix: i64,
    base: String,
    rates: HashMap<String, f64>,
}

/// Thread-safe currency state container.
struct CurrencyStore {
    inner: RwLock<CurrencySpec>,
}

impl CurrencyStore {
    fn new() -> Self {
        Self {
            inner: RwLock::new(CurrencySpec::usd()),
        }
    }

    fn set(&self, spec: CurrencySpec) {
        let mut guard = match self.inner.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = spec;
    }

    fn get(&self) -> CurrencySpec {
        let guard = match self.inner.read() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.clone()
    }
}

#[cfg(not(test))]
fn global_store() -> &'static CurrencyStore {
    static STORE: OnceLock<CurrencyStore> = OnceLock::new();
    STORE.get_or_init(CurrencyStore::new)
}

#[cfg(test)]
std::thread_local! {
    // Under unit tests, keep active currency per-thread so concurrent TUI/tray/MCP
    // unit tests asserting USD formatting never race with currency-switching tests.
    static TEST_ACTIVE: std::cell::RefCell<CurrencySpec> = std::cell::RefCell::new(CurrencySpec::usd());
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) static CURRENCY_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct TestCurrencyGuard {
    prev: CurrencySpec,
}

#[cfg(test)]
impl TestCurrencyGuard {
    pub(crate) fn set(spec: CurrencySpec) -> Self {
        let prev = active();
        set_active(spec);
        Self { prev }
    }
}

#[cfg(test)]
impl Drop for TestCurrencyGuard {
    fn drop(&mut self) {
        set_active(self.prev.clone());
    }
}

/// Normalize a 3-letter ISO 4217 currency code (e.g. `" eur "` -> `Some("EUR")`).
///
/// Returns `None` if the input is not exactly 3 ASCII alphabetic characters.
#[must_use]
pub fn normalized_code(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 3 && trimmed.chars().all(|c| c.is_ascii_alphabetic()) {
        Some(trimmed.to_ascii_uppercase())
    } else {
        None
    }
}

/// Validate and normalize a 3-letter ISO currency code for CLI / config inputs.
pub fn parse_currency_code(raw: &str) -> anyhow::Result<String> {
    normalized_code(raw).ok_or_else(|| {
        anyhow::anyhow!(
            "invalid currency code '{raw}': expected a 3-letter ISO 4217 code (e.g. USD, EUR, GBP, JPY)"
        )
    })
}

/// Look up built-in metadata for a normalized or case-insensitive currency code.
#[must_use]
pub fn lookup_builtin(code: &str) -> Option<&'static CurrencyMeta> {
    let upper = normalized_code(code)?;
    BUILTIN_CURRENCIES.iter().find(|m| m.code == upper)
}

/// Return true if `code` is a syntactically valid 3-letter ISO currency code.
#[must_use]
#[allow(dead_code)]
pub fn is_supported_code(code: &str) -> bool {
    normalized_code(code).is_some()
}

/// List all built-in currency codes in table order.
#[must_use]
#[allow(dead_code)]
pub fn builtin_codes() -> Vec<&'static str> {
    BUILTIN_CURRENCIES.iter().map(|m| m.code).collect()
}

/// Cycle to the next built-in currency code (for interactive settings UIs).
#[must_use]
#[allow(dead_code)]
pub fn next_builtin_code(current: &str) -> &'static str {
    let Some(norm) = normalized_code(current) else {
        return BUILTIN_CURRENCIES[0].code;
    };
    if let Some(pos) = BUILTIN_CURRENCIES.iter().position(|m| m.code == norm) {
        let next_idx = (pos + 1) % BUILTIN_CURRENCIES.len();
        BUILTIN_CURRENCIES[next_idx].code
    } else {
        BUILTIN_CURRENCIES[0].code
    }
}

/// Cycle to the previous built-in currency code (for interactive settings UIs).
#[must_use]
#[allow(dead_code)]
pub fn prev_builtin_code(current: &str) -> &'static str {
    let Some(norm) = normalized_code(current) else {
        return BUILTIN_CURRENCIES[0].code;
    };
    if let Some(pos) = BUILTIN_CURRENCIES.iter().position(|m| m.code == norm) {
        let prev_idx = if pos == 0 {
            BUILTIN_CURRENCIES.len() - 1
        } else {
            pos - 1
        };
        BUILTIN_CURRENCIES[prev_idx].code
    } else {
        BUILTIN_CURRENCIES[0].code
    }
}

#[must_use]
fn decimals_for_code(code: &str) -> u8 {
    if let Some(meta) = lookup_builtin(code) {
        meta.decimals
    } else if ZERO_DECIMAL_CODES.contains(&code) {
        0
    } else {
        2
    }
}

#[must_use]
fn spec_for_code_and_rate(code: &str, rate_per_usd: f64) -> CurrencySpec {
    if let Some(meta) = lookup_builtin(code) {
        CurrencySpec {
            code: meta.code.to_string(),
            symbol: meta.symbol.to_string(),
            decimals: meta.decimals,
            rate_per_usd,
        }
    } else {
        CurrencySpec {
            code: code.to_string(),
            symbol: code.to_string(),
            decimals: decimals_for_code(code),
            rate_per_usd,
        }
    }
}

#[must_use]
fn valid_rate(rate: Option<f64>) -> Option<f64> {
    match rate {
        Some(r) if r.is_finite() && r > 0.0 => Some(r),
        _ => None,
    }
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn load_fx_cache(path: &Path) -> Option<FxCacheFile> {
    let content = fs::read_to_string(path).ok()?;
    let parsed: FxCacheFile = serde_json::from_str(&content).ok()?;
    if !parsed.base.eq_ignore_ascii_case("USD") {
        return None;
    }
    Some(parsed)
}

fn save_fx_cache(path: &Path, cache: &FxCacheFile) {
    if let Ok(encoded) = serde_json::to_string_pretty(cache) {
        if let Err(err) = paths::write_file_atomic_private(path, encoded.as_bytes(), true) {
            eprintln!(
                "[tokemon] Warning: failed to write FX rate cache {}: {err}",
                path.display()
            );
        }
    }
}

fn parse_fx_rates_json(text: &str) -> Result<HashMap<String, f64>, String> {
    let val: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("invalid FX JSON: {e}"))?;
    let rates_obj = val
        .get("rates")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| "FX response missing 'rates' object".to_string())?;

    let mut rates = HashMap::with_capacity(rates_obj.len());
    for (k, v) in rates_obj {
        if let Some(code) = normalized_code(k) {
            if let Some(num) = v.as_f64() {
                if num.is_finite() && num > 0.0 {
                    rates.insert(code, num);
                }
            }
        }
    }
    rates.insert("USD".to_string(), 1.0);
    if rates.len() <= 1 {
        return Err("FX response contained no valid rates".to_string());
    }
    Ok(rates)
}

fn fetch_fx_rates_remote() -> Result<HashMap<String, f64>, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(HTTP_TOTAL_TIMEOUT)
        .timeout_connect(HTTP_CONNECT_TIMEOUT)
        .timeout_read(HTTP_READ_TIMEOUT)
        .build();
    let resp = agent
        .get(FX_API_URL)
        .call()
        .map_err(|e| format!("FX HTTP request failed: {e}"))?;
    let mut reader = resp.into_reader().take(MAX_FX_RESPONSE_BYTES);
    let mut body = String::new();
    reader
        .read_to_string(&mut body)
        .map_err(|e| format!("failed reading FX response: {e}"))?;
    parse_fx_rates_json(&body)
}

fn resolve_currency_with<F>(
    code: Option<&str>,
    fx_rate: Option<f64>,
    offline: bool,
    cache_dir: &Path,
    now_unix: i64,
    fetch_fn: F,
) -> CurrencySpec
where
    F: FnOnce() -> Result<HashMap<String, f64>, String>,
{
    let raw_code = match code {
        Some(c) if !c.trim().is_empty() => c,
        _ => return CurrencySpec::usd(),
    };

    let Some(norm_code) = normalized_code(raw_code) else {
        eprintln!("[tokemon] Warning: invalid currency code '{raw_code}'; falling back to USD");
        return CurrencySpec::usd();
    };

    if norm_code == "USD" {
        return CurrencySpec::usd();
    }

    if let Some(manual) = valid_rate(fx_rate) {
        return spec_for_code_and_rate(&norm_code, manual);
    }

    if let Some(bad) = fx_rate {
        eprintln!(
            "[tokemon] Warning: invalid fx_rate ({bad}) for {norm_code}; using cached/fallback rate"
        );
    }

    let cache_path = cache_dir.join(FX_CACHE_FILENAME);
    let cached = load_fx_cache(&cache_path);
    let cache_is_fresh = cached.as_ref().is_some_and(|c| {
        let age = now_unix.saturating_sub(c.fetched_at_unix);
        (0..FX_CACHE_TTL_SECS).contains(&age)
    });

    if cache_is_fresh {
        if let Some(rate) = cached
            .as_ref()
            .and_then(|c| c.rates.get(&norm_code).copied())
            .and_then(|r| valid_rate(Some(r)))
        {
            return spec_for_code_and_rate(&norm_code, rate);
        }
    }

    if !offline {
        match fetch_fn() {
            Ok(rates) => {
                let fresh = FxCacheFile {
                    fetched_at_unix: now_unix,
                    base: "USD".to_string(),
                    rates,
                };
                save_fx_cache(&cache_path, &fresh);
                if let Some(rate) = fresh
                    .rates
                    .get(&norm_code)
                    .copied()
                    .and_then(|r| valid_rate(Some(r)))
                {
                    return spec_for_code_and_rate(&norm_code, rate);
                }
            }
            Err(err) => {
                if lookup_builtin(&norm_code).is_none() && cached.is_none() {
                    eprintln!("[tokemon] Warning: {err}");
                }
            }
        }
    }

    // Fall back to stale cached rate before hardcoded built-in fallback.
    if let Some(stale_rate) = cached
        .as_ref()
        .and_then(|c| c.rates.get(&norm_code).copied())
        .and_then(|r| valid_rate(Some(r)))
    {
        return spec_for_code_and_rate(&norm_code, stale_rate);
    }

    if let Some(meta) = lookup_builtin(&norm_code) {
        return spec_for_code_and_rate(meta.code, meta.fallback_rate);
    }

    eprintln!(
        "[tokemon] Warning: FX rate unavailable for '{norm_code}' (set fx_rate or --fx-rate); falling back to USD"
    );
    CurrencySpec::usd()
}

/// Resolve a display currency specification from config/CLI inputs using disk cache and optional FX fetch.
#[must_use]
pub fn resolve_currency(code: Option<&str>, fx_rate: Option<f64>, offline: bool) -> CurrencySpec {
    resolve_currency_with(
        code,
        fx_rate,
        offline,
        &paths::cache_dir(),
        current_unix_secs(),
        fetch_fx_rates_remote,
    )
}

/// Resolve and install the active display currency from config/CLI parameters.
pub fn set_active_from_config(
    code: Option<&str>,
    fx_rate: Option<f64>,
    offline: bool,
) -> CurrencySpec {
    let spec = resolve_currency(code, fx_rate, offline);
    set_active(spec.clone());
    spec
}

/// Directly set the active display currency specification.
pub fn set_active(spec: CurrencySpec) {
    #[cfg(not(test))]
    {
        global_store().set(spec);
    }
    #[cfg(test)]
    {
        TEST_ACTIVE.with(|cell| {
            *cell.borrow_mut() = spec;
        });
    }
}

/// Reset the active display currency back to canonical USD.
#[allow(dead_code)]
pub fn reset_to_usd() {
    set_active(CurrencySpec::usd());
}

/// Return a snapshot of the currently active display currency specification.
#[must_use]
pub fn active() -> CurrencySpec {
    #[cfg(not(test))]
    {
        global_store().get()
    }
    #[cfg(test)]
    {
        TEST_ACTIVE.with(|cell| cell.borrow().clone())
    }
}

/// Return the currently active 3-letter currency code (e.g. `"USD"`, `"EUR"`).
#[must_use]
#[allow(dead_code)]
pub fn active_code() -> String {
    active().code
}

/// Return the currently active display symbol (e.g. `"$"`, `"€"`, `"CHF"`).
#[must_use]
#[allow(dead_code)]
pub fn active_symbol() -> String {
    active().symbol
}

/// Return the currently active conversion multiplier relative to 1 USD.
#[must_use]
#[allow(dead_code)]
pub fn active_rate() -> f64 {
    active().rate_per_usd
}

/// Return the display decimal places of the active currency (`0` or `2`).
#[must_use]
#[allow(dead_code)]
pub fn active_decimals() -> u8 {
    active().decimals
}

/// Convert a USD amount using an explicit positive FX rate.
#[must_use]
pub fn convert_usd(usd: f64, rate: f64) -> f64 {
    if !usd.is_finite() || !rate.is_finite() || rate <= 0.0 {
        0.0
    } else {
        usd * rate
    }
}

/// Convert a USD amount into the currently active display currency.
#[must_use]
#[allow(dead_code)]
pub fn convert_usd_active(usd: f64) -> f64 {
    convert_usd(usd, active_rate())
}

/// Pure formatter converting a USD cost to `code` using `fx_rate` (or built-in fallback rate).
///
/// Does not perform disk or network I/O.
#[must_use]
#[allow(dead_code)]
pub fn format_cost(usd: f64, code: &str, fx_rate: Option<f64>) -> String {
    let spec = match normalized_code(code) {
        Some(norm) if norm == "USD" => CurrencySpec::usd(),
        Some(norm) => {
            let rate = valid_rate(fx_rate)
                .or_else(|| lookup_builtin(&norm).map(|m| m.fallback_rate))
                .unwrap_or(1.0);
            spec_for_code_and_rate(&norm, rate)
        }
        None => CurrencySpec::usd(),
    };
    format_cost_with_spec(usd, &spec)
}

/// Format a USD cost using an explicit [`CurrencySpec`] with magnitude-adaptive precision.
///
/// For 2-decimal currencies:
/// - `0.00` for zero
/// - 4 decimal places for non-zero values `< 0.01`
/// - 0 decimal places for values `>= 100.0`
/// - 2 decimal places otherwise
///
/// For 0-decimal currencies (e.g. `JPY`, `KRW`):
/// - `0` for zero
/// - 2 decimal places for sub-unit values `0 < abs < 1.0`
/// - 0 decimal places otherwise
#[must_use]
pub fn format_cost_with_spec(usd: f64, spec: &CurrencySpec) -> String {
    let val = convert_usd(usd, spec.rate_per_usd);
    let prefix = spec.prefix();
    if !val.is_finite() {
        return if spec.decimals == 0 {
            format!("{prefix}0")
        } else {
            format!("{prefix}0.00")
        };
    }

    let sign = if val < 0.0 { "-" } else { "" };
    let abs = val.abs();

    if spec.decimals == 0 {
        let rounded = (abs * 100.0).round() / 100.0;
        if rounded == 0.0 {
            format!("{prefix}0")
        } else if rounded < 1.0 {
            format!("{sign}{prefix}{rounded:.2}")
        } else {
            format!("{sign}{prefix}{:.0}", abs.round())
        }
    } else {
        let rounded = (abs * 10_000.0).round() / 10_000.0;
        if rounded == 0.0 {
            format!("{prefix}0.00")
        } else if rounded < 0.01 {
            format!("{sign}{prefix}{rounded:.4}")
        } else if rounded >= 100.0 {
            format!("{sign}{prefix}{rounded:.0}")
        } else {
            format!("{sign}{prefix}{rounded:.2}")
        }
    }
}

/// Format a USD cost using the currently active display currency.
#[must_use]
pub fn format_cost_active(usd: f64) -> String {
    let spec = active();
    format_cost_with_spec(usd, &spec)
}

/// Format a USD amount with fixed currency decimals (e.g. burn rates `$30.00`, budgets `$120.00` or `¥4500`).
#[must_use]
pub fn format_fixed_with_spec(usd: f64, spec: &CurrencySpec) -> String {
    let val = convert_usd(usd, spec.rate_per_usd);
    let prefix = spec.prefix();
    if !val.is_finite() {
        return if spec.decimals == 0 {
            format!("{prefix}0")
        } else {
            format!("{prefix}0.00")
        };
    }

    let sign = if val < 0.0 { "-" } else { "" };
    let abs = val.abs();

    if spec.decimals == 0 {
        let rounded = abs.round();
        if rounded == 0.0 {
            format!("{prefix}0")
        } else {
            format!("{sign}{prefix}{rounded:.0}")
        }
    } else {
        let rounded = (abs * 100.0).round() / 100.0;
        if rounded == 0.0 {
            format!("{prefix}0.00")
        } else {
            format!("{sign}{prefix}{rounded:.2}")
        }
    }
}

/// Format a USD amount with fixed decimals in the active display currency.
#[must_use]
pub fn format_fixed_active(usd: f64) -> String {
    let spec = active();
    format_fixed_with_spec(usd, &spec)
}

/// Format a USD limit/threshold compactly as a whole currency amount when `>= 1.0` (e.g. `$50`, `€45`, `¥7500`).
#[must_use]
pub fn format_whole_with_spec(usd: f64, spec: &CurrencySpec) -> String {
    let val = convert_usd(usd, spec.rate_per_usd);
    let prefix = spec.prefix();
    if !val.is_finite() {
        return format!("{prefix}0");
    }

    let sign = if val < 0.0 { "-" } else { "" };
    let abs = val.abs();

    if abs == 0.0 {
        format!("{prefix}0")
    } else if abs < 1.0 && spec.decimals > 0 {
        format!("{sign}{prefix}{abs:.2}")
    } else {
        format!("{sign}{prefix}{:.0}", abs.round())
    }
}

/// Format a USD limit/threshold compactly in the active display currency.
#[must_use]
pub fn format_whole_active(usd: f64) -> String {
    let spec = active();
    format_whole_with_spec(usd, &spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_validates_currency_codes() {
        assert_eq!(normalized_code(" eur "), Some("EUR".to_string()));
        assert_eq!(normalized_code("Usd"), Some("USD".to_string()));
        assert_eq!(normalized_code("jpy"), Some("JPY".to_string()));
        assert_eq!(normalized_code("US"), None);
        assert_eq!(normalized_code("EURO"), None);
        assert_eq!(normalized_code("123"), None);
        assert_eq!(normalized_code("€"), None);
        assert!(parse_currency_code("gbp").is_ok());
        assert!(parse_currency_code("invalid").is_err());
        assert!(is_supported_code("xyz"));
        assert!(!is_supported_code("xy"));
    }

    #[test]
    fn builtin_cycling_wraps_cleanly() {
        assert_eq!(next_builtin_code("USD"), "EUR");
        assert_eq!(next_builtin_code("VND"), "USD");
        assert_eq!(next_builtin_code("UNKNOWN"), "USD");
        assert!(builtin_codes().contains(&"INR"));
        assert!(builtin_codes().contains(&"CNY"));
    }

    #[test]
    fn formats_adaptive_fixed_and_whole_costs_across_currencies() {
        // USD canonical
        assert_eq!(format_cost(0.0, "USD", None), "$0.00");
        assert_eq!(format_cost(0.005, "USD", None), "$0.0050");
        assert_eq!(format_cost(1.50, "USD", None), "$1.50");
        assert_eq!(format_cost(123.4, "USD", None), "$123");

        // Multi-byte UTF-8 symbols (EUR €, GBP £, INR ₹, JPY ¥)
        assert_eq!(format_cost(10.0, "EUR", Some(0.9)), "€9.00");
        assert_eq!(format_cost(0.005, "EUR", Some(0.8)), "€0.0040");
        assert_eq!(format_cost(10.0, "GBP", Some(0.8)), "£8.00");
        assert_eq!(format_cost(1.0, "INR", Some(85.0)), "₹85.00");
        assert_eq!(format_cost(2.0, "INR", Some(85.0)), "₹170");
        assert_eq!(format_cost(0.0, "JPY", Some(150.0)), "¥0");
        assert_eq!(format_cost(1.0, "JPY", Some(150.0)), "¥150");
        assert_eq!(format_cost(0.002, "JPY", Some(150.0)), "¥0.30");

        // Alphabetic symbol spacing & custom 3-letter code
        assert_eq!(format_cost(10.0, "CHF", Some(0.9)), "CHF 9.00");
        assert_eq!(format_cost(10.0, "XYZ", Some(2.5)), "XYZ 25.00");

        // Negative values & zero-avoidance
        assert_eq!(format_cost(-1.25, "EUR", Some(1.0)), "-€1.25");
        assert_eq!(format_cost(-0.0, "EUR", Some(1.0)), "€0.00");
        assert_eq!(format_cost(f64::NAN, "EUR", Some(1.0)), "€0.00");

        // Fixed & whole helpers
        let eur = CurrencySpec {
            code: "EUR".into(),
            symbol: "€".into(),
            decimals: 2,
            rate_per_usd: 0.9,
        };
        assert_eq!(format_fixed_with_spec(120.0, &eur), "€108.00");
        assert_eq!(format_whole_with_spec(50.0, &eur), "€45");

        let jpy = CurrencySpec {
            code: "JPY".into(),
            symbol: "¥".into(),
            decimals: 0,
            rate_per_usd: 150.0,
        };
        assert_eq!(format_fixed_with_spec(30.0, &jpy), "¥4500");
        assert_eq!(format_whole_with_spec(50.0, &jpy), "¥7500");
    }

    #[test]
    fn manual_fx_rate_overrides_cache_and_never_fetches() {
        let dir = tempfile::tempdir().unwrap();
        let cache = FxCacheFile {
            fetched_at_unix: 1000,
            base: "USD".to_string(),
            rates: HashMap::from([("EUR".to_string(), 0.91)]),
        };
        save_fx_cache(&dir.path().join(FX_CACHE_FILENAME), &cache);

        let mut fetch_called = false;
        let spec = resolve_currency_with(Some("EUR"), Some(0.75), false, dir.path(), 1010, || {
            fetch_called = true;
            Ok(HashMap::from([("EUR".to_string(), 0.99)]))
        });
        assert!(!fetch_called);
        assert_eq!(spec.code, "EUR");
        assert_eq!(spec.symbol, "€");
        assert!((spec.rate_per_usd - 0.75).abs() < 1e-9);
    }

    #[test]
    fn fx_cache_ttl_fetch_and_offline_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join(FX_CACHE_FILENAME);

        // 1. Online fetch populates cache when missing
        let spec = resolve_currency_with(Some("EUR"), None, false, dir.path(), 10_000, || {
            Ok(HashMap::from([
                ("EUR".to_string(), 0.94),
                ("XYZ".to_string(), 3.25),
            ]))
        });
        assert!((spec.rate_per_usd - 0.94).abs() < 1e-9);
        assert!(cache_path.is_file());

        // 2. Fresh cache hit does not invoke fetch_fn
        let cached_custom =
            resolve_currency_with(Some("XYZ"), None, false, dir.path(), 10_100, || {
                panic!("fresh cache must not trigger network fetch");
            });
        assert_eq!(cached_custom.code, "XYZ");
        assert_eq!(cached_custom.symbol, "XYZ");
        assert!((cached_custom.rate_per_usd - 3.25).abs() < 1e-9);

        // 3. Expired cache + offline uses stale cache rate instead of hardcoded fallback
        let stale = resolve_currency_with(
            Some("EUR"),
            None,
            true,
            dir.path(),
            10_000 + FX_CACHE_TTL_SECS + 60,
            || panic!("offline mode must not trigger network fetch"),
        );
        assert!((stale.rate_per_usd - 0.94).abs() < 1e-9);

        // 4. Missing cache + offline uses built-in fallback for known currencies
        let empty_dir = tempfile::tempdir().unwrap();
        let fallback_jpy =
            resolve_currency_with(Some("JPY"), None, true, empty_dir.path(), 10_000, || {
                panic!("offline mode must not fetch")
            });
        assert_eq!(fallback_jpy.code, "JPY");
        assert_eq!(fallback_jpy.decimals, 0);
        assert!((fallback_jpy.rate_per_usd - 150.0).abs() < 1e-9);

        // 5. Missing cache + failed network uses built-in fallback for known currencies
        let net_err_eur =
            resolve_currency_with(Some("EUR"), None, false, empty_dir.path(), 10_000, || {
                Err("network unreachable".to_string())
            });
        assert_eq!(net_err_eur.code, "EUR");
        assert!((net_err_eur.rate_per_usd - 0.92).abs() < 1e-9);

        // 6. Custom unknown code offline without fx_rate falls back safely to USD
        let unknown_custom =
            resolve_currency_with(Some("QZX"), None, true, empty_dir.path(), 10_000, || {
                Err("offline".to_string())
            });
        assert_eq!(unknown_custom, CurrencySpec::usd());
    }

    #[test]
    fn parses_fx_api_json_and_ignores_invalid_entries() {
        let payload = r#"{
            "result": "success",
            "base_code": "USD",
            "rates": {
                "usd": 1,
                "EUR": 0.93,
                "BAD_CODE": 2.0,
                "ZERO": 0.0,
                "NEG": -1.5,
                "JPY": 152.4
            }
        }"#;
        let parsed = parse_fx_rates_json(payload).expect("valid fx rates");
        assert_eq!(parsed.get("EUR"), Some(&0.93));
        assert_eq!(parsed.get("JPY"), Some(&152.4));
        assert_eq!(parsed.get("USD"), Some(&1.0));
        assert!(!parsed.contains_key("ZERO"));
        assert!(!parsed.contains_key("NEG"));
        assert!(!parsed.contains_key("BAD_CODE"));
    }

    #[test]
    fn active_currency_state_and_store_are_thread_safe() {
        let _guard = TestCurrencyGuard::set(CurrencySpec {
            code: "EUR".into(),
            symbol: "€".into(),
            decimals: 2,
            rate_per_usd: 0.9,
        });
        assert_eq!(active_code(), "EUR");
        assert_eq!(active_symbol(), "€");
        assert!((active_rate() - 0.9).abs() < 1e-9);
        assert_eq!(active_decimals(), 2);
        assert!((convert_usd_active(10.0) - 9.0).abs() < 1e-9);
        assert_eq!(format_cost_active(10.0), "€9.00");

        reset_to_usd();
        assert_eq!(active_code(), "USD");
        assert_eq!(active_symbol(), "$");

        // Concurrent RwLock stress test on CurrencyStore
        let store = std::sync::Arc::new(CurrencyStore::new());
        std::thread::scope(|scope| {
            for idx in 0..8 {
                let s = std::sync::Arc::clone(&store);
                scope.spawn(move || {
                    for iter in 0..50 {
                        if (idx + iter) % 2 == 0 {
                            s.set(CurrencySpec {
                                code: "JPY".into(),
                                symbol: "¥".into(),
                                decimals: 0,
                                rate_per_usd: 150.0,
                            });
                        } else {
                            let snap = s.get();
                            assert!(!snap.code.is_empty());
                            assert!(snap.rate_per_usd > 0.0);
                        }
                    }
                });
            }
        });
    }
}
