use std::borrow::Cow;
use std::fs;
use std::io::{BufRead, BufReader};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Result, TokemonError};
use crate::timestamp;
use crate::types::Record;

/// Configuration trait for generic JSONL sources.
///
/// Implement this with a zero-sized type to define a new source:
/// ```ignore
/// pub struct KimiConfig;
/// impl JsonlSourceConfig for KimiConfig {
///     const NAME: &'static str = "kimi";
///     const DISPLAY_NAME: &'static str = "Kimi";
///     fn base_dir() -> PathBuf { paths::home_dir().join(".kimi/sessions") }
/// }
/// pub type KimiSource = JsonlSource<KimiConfig>;
/// ```
pub trait JsonlSourceConfig: Send + Sync + 'static {
    const NAME: &'static str;
    const DISPLAY_NAME: &'static str;
    const HAS_CACHE_TOKENS: bool = false;
    const HAS_REQUEST_IDS: bool = false;
    const MAX_DEPTH: usize = 5;
    fn base_dir() -> PathBuf;
}

/// Generic JSONL source that handles the common pattern of:
/// - Reading `**/*.jsonl` files from a base directory
/// - Parsing lines with `type`, `timestamp`, `model`, `usage` fields
/// - Filtering for "assistant" or "response" type lines
/// - Extracting token counts from usage data
pub struct JsonlSource<C: JsonlSourceConfig> {
    base_dir: PathBuf,
    _config: PhantomData<C>,
}

impl<C: JsonlSourceConfig> Default for JsonlSource<C> {
    fn default() -> Self {
        Self::new()
    }
}

impl<C: JsonlSourceConfig> JsonlSource<C> {
    pub fn new() -> Self {
        Self {
            base_dir: C::base_dir(),
            _config: PhantomData,
        }
    }
}

/// Unified deserialization struct for all JSONL providers.
/// Fields not present in the JSON are deserialized as None.
#[derive(Deserialize)]
struct JsonlLine {
    #[serde(rename = "type")]
    line_type: Option<String>,
    timestamp: Option<String>,
    model: Option<String>,
    usage: Option<JsonlUsage>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    #[serde(rename = "messageId")]
    message_id: Option<String>,
}

#[derive(Deserialize)]
struct JsonlUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    cache_creation_tokens: Option<u64>,
}

impl<C: JsonlSourceConfig> super::Source for JsonlSource<C> {
    fn name(&self) -> &'static str {
        C::NAME
    }

    fn display_name(&self) -> &'static str {
        C::DISPLAY_NAME
    }

    fn data_dir(&self) -> PathBuf {
        self.base_dir.clone()
    }

    fn discover_files(&self) -> Vec<PathBuf> {
        super::discover::walk_by_ext(&self.base_dir, "jsonl", C::MAX_DEPTH)
    }

    fn parse_file(&self, path: &Path) -> Result<Vec<Record>> {
        let file = fs::File::open(path).map_err(TokemonError::Io)?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let session_id = timestamp::extract_session_id(path);

        let mut io_errors = 0u64;
        let mut json_errors = 0u64;
        let mut entries = Vec::new();
        let mut line = String::with_capacity(4096);

        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    if io_errors == 0 {
                        eprintln!(
                            "[tokemon] Warning: I/O error reading {}: {}",
                            path.display(),
                            e
                        );
                    }
                    io_errors += 1;
                    if e.kind() == std::io::ErrorKind::InvalidData {
                        continue;
                    }
                    break;
                }
            }

            if !(line.contains("\"assistant\"") || line.contains("\"response\"")) {
                continue;
            }

            let Ok(parsed) = serde_json::from_str::<JsonlLine>(&line) else {
                json_errors += 1;
                continue;
            };

            if !matches!(parsed.line_type.as_deref(), Some("assistant" | "response")) {
                continue;
            }
            let Some(usage) = parsed.usage else {
                continue;
            };
            let Some(timestamp) = parsed
                .timestamp
                .as_deref()
                .and_then(timestamp::parse_timestamp)
            else {
                continue;
            };

            entries.push(Record {
                timestamp,
                provider: Cow::Borrowed(C::NAME),
                model: parsed.model,
                input_tokens: usage.input_tokens.unwrap_or(0),
                output_tokens: usage.output_tokens.unwrap_or(0),
                cache_read_tokens: if C::HAS_CACHE_TOKENS {
                    usage.cache_read_tokens.unwrap_or(0)
                } else {
                    0
                },
                cache_creation_tokens: if C::HAS_CACHE_TOKENS {
                    usage.cache_creation_tokens.unwrap_or(0)
                } else {
                    0
                },
                cache_creation_1h_tokens: 0,
                thinking_tokens: 0,
                cost_usd: None,
                message_id: if C::HAS_REQUEST_IDS {
                    parsed.message_id
                } else {
                    None
                },
                request_id: if C::HAS_REQUEST_IDS {
                    parsed.request_id
                } else {
                    None
                },
                session_id: session_id.clone(),
            });
        }

        if io_errors > 0 {
            eprintln!(
                "[tokemon] Warning: skipped {io_errors} lines in {} due to I/O errors",
                path.display()
            );
        }
        if json_errors > 0 {
            eprintln!(
                "[tokemon] Warning: skipped {json_errors} malformed JSON lines in {}",
                path.display()
            );
        }

        Ok(entries)
    }
}
