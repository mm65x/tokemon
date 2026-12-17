//! RFC-4180 CSV parsing, header-indexed lookup, and cell-quoting utilities.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, BufRead, Write};

/// Errors returned while parsing RFC-4180 CSV streams.
#[derive(Debug)]
pub enum CsvError {
    Io(io::Error),
    UnclosedQuote { row: usize },
}

impl fmt::Display for CsvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "CSV I/O error: {err}"),
            Self::UnclosedQuote { row } => {
                write!(
                    f,
                    "malformed CSV: unclosed quoted field starting on row {row}"
                )
            }
        }
    }
}

impl std::error::Error for CsvError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::UnclosedQuote { .. } => None,
        }
    }
}

impl From<io::Error> for CsvError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Normalize a CSV header cell for case-insensitive alias lookup.
///
/// Strips parenthetical characters, currency markers, and surrounding whitespace,
/// converts letters to ASCII lowercase, and collapses separators (` `, `-`, `/`, `_`)
/// into single underscores.
#[must_use]
pub fn normalize_header(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('\u{feff}');
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_underscore = true;

    for ch in trimmed.chars() {
        if matches!(ch, '$' | '(' | ')' | '[' | ']') {
            continue;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if matches!(ch, ' ' | '\t' | '-' | '_' | '/' | '.') && !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }

    while out.ends_with('_') {
        out.pop();
    }
    out
}

/// Header index mapping for column-name and alias lookups.
#[derive(Debug, Clone)]
pub struct CsvHeader {
    columns: Vec<String>,
    normalized: Vec<String>,
    index_by_exact_lower: HashMap<String, usize>,
    index_by_normalized: HashMap<String, usize>,
}

impl CsvHeader {
    /// Build a header index from the first parsed CSV record.
    #[must_use]
    pub fn from_row(row: &[String]) -> Self {
        let mut columns = Vec::with_capacity(row.len());
        let mut normalized = Vec::with_capacity(row.len());
        let mut index_by_exact_lower = HashMap::with_capacity(row.len());
        let mut index_by_normalized = HashMap::with_capacity(row.len());

        for (idx, cell) in row.iter().enumerate() {
            let clean = cell.trim().trim_start_matches('\u{feff}').to_string();
            let lower = clean.to_ascii_lowercase();
            let norm = normalize_header(&clean);
            index_by_exact_lower.entry(lower).or_insert(idx);
            if !norm.is_empty() {
                index_by_normalized.entry(norm.clone()).or_insert(idx);
            }
            columns.push(clean);
            normalized.push(norm);
        }

        Self {
            columns,
            normalized,
            index_by_exact_lower,
            index_by_normalized,
        }
    }

    /// Number of columns in the header row.
    #[allow(dead_code)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.columns.len()
    }

    /// Whether the header contains zero columns.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    /// Raw trimmed header column names.
    #[must_use]
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// Normalized header column names (lowercase snake_case).
    #[allow(dead_code)]
    #[must_use]
    pub fn normalized_columns(&self) -> &[String] {
        &self.normalized
    }

    /// Find the column index for `name` (case-insensitive exact or normalized match).
    #[must_use]
    pub fn index_of(&self, name: &str) -> Option<usize> {
        let lower = name.trim().to_ascii_lowercase();
        if let Some(&idx) = self.index_by_exact_lower.get(&lower) {
            return Some(idx);
        }
        let norm = normalize_header(name);
        self.index_by_normalized.get(&norm).copied()
    }

    /// Find the column index matching the first alias present in `aliases`.
    #[must_use]
    pub fn index_of_any(&self, aliases: &[&str]) -> Option<usize> {
        for alias in aliases {
            if let Some(idx) = self.index_of(alias) {
                return Some(idx);
            }
        }
        None
    }

    /// Look up a cell in `row` by column name (case-insensitive / normalized).
    #[must_use]
    pub fn get<'a>(&self, row: &'a [String], name: &str) -> Option<&'a str> {
        let idx = self.index_of(name)?;
        row.get(idx).map(String::as_str)
    }

    /// Look up a cell in `row` using the first matching alias in `aliases`.
    #[must_use]
    pub fn get_any<'a>(&self, row: &'a [String], aliases: &[&str]) -> Option<&'a str> {
        let idx = self.index_of_any(aliases)?;
        row.get(idx).map(String::as_str)
    }

    /// Return `true` if any alias exists in this header.
    #[must_use]
    pub fn has_any(&self, aliases: &[&str]) -> bool {
        self.index_of_any(aliases).is_some()
    }
}

/// Streaming RFC-4180 CSV reader over any `BufRead`.
///
/// Supports quoted fields, `""` escapes, commas and embedded newlines inside quotes,
/// CRLF and LF line endings, and leading UTF-8 BOM removal.
pub struct CsvReader<R> {
    reader: R,
    first_record: bool,
    row_num: usize,
    buf: String,
}

impl<R: BufRead> CsvReader<R> {
    /// Construct a new CSV reader wrapping `reader`.
    #[must_use]
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            first_record: true,
            row_num: 0,
            buf: String::new(),
        }
    }

    /// Read the next non-empty CSV record, returning `Ok(None)` at EOF.
    pub fn next_record(&mut self) -> Result<Option<Vec<String>>, CsvError> {
        loop {
            self.buf.clear();
            let start_row = self.row_num + 1;
            let mut in_quotes = false;
            let mut has_any_bytes = false;

            loop {
                let mut line = String::new();
                let n = self.reader.read_line(&mut line)?;
                if n == 0 {
                    if in_quotes {
                        return Err(CsvError::UnclosedQuote { row: start_row });
                    }
                    if !has_any_bytes {
                        return Ok(None);
                    }
                    break;
                }

                self.row_num += 1;
                has_any_bytes = true;

                if self.first_record && self.buf.is_empty() {
                    if let Some(stripped) = line.strip_prefix('\u{feff}') {
                        line = stripped.to_string();
                    }
                }

                self.buf.push_str(&line);
                in_quotes = quote_state_after(&self.buf);
                if !in_quotes {
                    break;
                }
            }

            self.first_record = false;

            let trimmed_end = self.buf.trim_end_matches(['\r', '\n']);
            if trimmed_end.is_empty() {
                continue;
            }

            let fields = parse_record_unchecked(trimmed_end);
            return Ok(Some(fields));
        }
    }
}

/// Compute whether `s` ends inside an open quoted field per RFC-4180.
#[must_use]
fn quote_state_after(s: &str) -> bool {
    let mut in_quotes = false;
    let mut at_field_start = true;
    let mut chars = s.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                } else {
                    in_quotes = false;
                }
            }
        } else if at_field_start && c == '"' {
            in_quotes = true;
            at_field_start = false;
        } else if c == ',' || c == '\r' || c == '\n' {
            at_field_start = true;
        } else if !(at_field_start && (c == ' ' || c == '\t')) {
            at_field_start = false;
        }
    }

    in_quotes
}

/// Parse a complete single logical RFC-4180 record string (which may contain embedded newlines).
#[must_use]
fn parse_record_unchecked(raw: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut at_field_start = true;
    let mut chars = raw.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    cur.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else if at_field_start && c == '"' {
            cur.clear();
            in_quotes = true;
            at_field_start = false;
        } else if c == ',' {
            fields.push(std::mem::take(&mut cur));
            at_field_start = true;
        } else if at_field_start && (c == ' ' || c == '\t') {
            cur.push(c);
        } else {
            at_field_start = false;
            cur.push(c);
        }
    }

    fields.push(cur);
    fields
}

/// Parse a single CSV line into fields (handling quotes and `""` escapes).
#[allow(dead_code)]
#[must_use]
pub fn parse_csv_row(line: &str) -> Vec<String> {
    let cleaned = line
        .trim_start_matches('\u{feff}')
        .trim_end_matches(['\r', '\n']);
    parse_record_unchecked(cleaned)
}

/// Parse an entire CSV string into records, handling BOM, CRLF/LF, and multiline quoted fields.
#[allow(dead_code)]
pub fn parse_csv_str(input: &str) -> Result<Vec<Vec<String>>, CsvError> {
    parse_csv_reader(io::Cursor::new(input.as_bytes()))
}

/// Parse all CSV records from a `BufRead` stream.
#[allow(dead_code)]
pub fn parse_csv_reader<R: BufRead>(reader: R) -> Result<Vec<Vec<String>>, CsvError> {
    let mut csv = CsvReader::new(reader);
    let mut rows = Vec::new();
    while let Some(row) = csv.next_record()? {
        rows.push(row);
    }
    Ok(rows)
}

/// Quote a single CSV cell according to RFC-4180 when it contains `,`, `"`, `\n`, or `\r`.
#[allow(dead_code)]
#[must_use]
pub fn quote_csv_cell(cell: &str) -> String {
    if cell.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", cell.replace('"', "\"\""))
    } else {
        cell.to_string()
    }
}

/// Format a slice/iterator of cells into a single RFC-4180 CSV row string (without trailing newline).
#[allow(dead_code)]
#[must_use]
pub fn format_csv_row<I, S>(cells: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    cells
        .into_iter()
        .map(|c| quote_csv_cell(c.as_ref()))
        .collect::<Vec<_>>()
        .join(",")
}

/// Write a single RFC-4180 CSV row terminated with `\n` to `writer`.
#[allow(dead_code)]
pub fn write_csv_row<W, I, S>(writer: &mut W, cells: I) -> io::Result<()>
where
    W: Write,
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    writeln!(writer, "{}", format_csv_row(cells))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bom_crlf_quotes_and_embedded_newlines() {
        let csv = "\u{feff}Date,Model,Notes,Cost\r\n\
                   2026-03-01,\"claude-sonnet-4, custom\",\"line 1\r\n\"\"quoted\"\"\nline 3\",1.25\r\n\
                   \r\n\
                   2026-03-02,gpt-4o,plain,0.50\n";
        let rows = parse_csv_str(csv).expect("parse csv");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], vec!["Date", "Model", "Notes", "Cost"]);
        assert_eq!(
            rows[1],
            vec![
                "2026-03-01",
                "claude-sonnet-4, custom",
                "line 1\r\n\"quoted\"\nline 3",
                "1.25"
            ]
        );
        assert_eq!(rows[2], vec!["2026-03-02", "gpt-4o", "plain", "0.50"]);
    }

    #[test]
    fn rejects_unclosed_quoted_field() {
        let csv = "Date,Model\n2026-03-01,\"unterminated\n";
        let err = parse_csv_str(csv).expect_err("should fail on unclosed quote");
        assert!(err.to_string().contains("unclosed quoted field"));
    }

    #[test]
    fn header_lookup_supports_case_insensitive_and_normalized_aliases() {
        let header_row =
            parse_csv_row("\u{feff}Usage Date (UTC),Model Name,Input (w/ Cache Write),Cost ($)");
        let header = CsvHeader::from_row(&header_row);
        assert_eq!(header.len(), 4);
        assert_eq!(header.index_of("usage date (utc)"), Some(0));
        assert_eq!(header.index_of("usage_date_utc"), Some(0));
        assert_eq!(header.index_of_any(&["model", "model_name"]), Some(1));
        assert_eq!(header.index_of("input_w_cache_write"), Some(2));
        assert_eq!(header.index_of("cost"), Some(3));

        let row = vec![
            "2026-03-01".to_string(),
            "claude-opus-4-6".to_string(),
            "1500".to_string(),
            "0.05".to_string(),
        ];
        assert_eq!(header.get(&row, "MODEL_NAME"), Some("claude-opus-4-6"));
        assert_eq!(header.get_any(&row, &["cost_usd", "cost"]), Some("0.05"));
    }

    #[test]
    fn csv_quoting_and_writing_roundtrip() {
        let cells = ["2026-03-01", "a, b", "say \"hi\"", "line1\nline2"];
        let formatted = format_csv_row(cells);
        assert_eq!(
            formatted,
            "2026-03-01,\"a, b\",\"say \"\"hi\"\"\",\"line1\nline2\""
        );
        let parsed = parse_csv_str(&format!("{formatted}\n")).expect("roundtrip");
        assert_eq!(parsed[0], cells);

        let mut out = Vec::new();
        write_csv_row(&mut out, ["x", "y,z"]).expect("write row");
        assert_eq!(String::from_utf8(out).unwrap(), "x,\"y,z\"\n");
    }
}
