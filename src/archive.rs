//! Portable, checksummed JSON archives of usage records (`export` / `import`).

use std::fs;
use std::path::Path;

use anyhow::bail;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::TimezoneMode;
use crate::paths;
use crate::rollup;
use crate::types::Record;

pub const ARCHIVE_SCHEMA_VERSION: u32 = 1;

/// Portable, integrity-checked archive envelope of tokemon usage entries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveEnvelope {
    pub schema_version: u32,
    pub tokemon_version: String,
    pub exported_at: DateTime<Utc>,
    pub entry_count: usize,
    pub sha256: String,
    pub entries: Vec<Record>,
}

/// Compute lowercase hex SHA-256 over the canonical compact JSON serialization of `entries`.
pub fn sha256_entries(entries: &[Record]) -> anyhow::Result<String> {
    use std::fmt::Write as _;

    let payload = serde_json::to_vec(entries)?;
    let digest = Sha256::digest(&payload);
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

/// Construct an [`ArchiveEnvelope`] with current metadata and integrity checksum.
pub fn build_envelope(entries: Vec<Record>) -> anyhow::Result<ArchiveEnvelope> {
    let sha256 = sha256_entries(&entries)?;
    Ok(ArchiveEnvelope {
        schema_version: ARCHIVE_SCHEMA_VERSION,
        tokemon_version: env!("CARGO_PKG_VERSION").to_string(),
        exported_at: Utc::now(),
        entry_count: entries.len(),
        sha256,
        entries,
    })
}

/// Write an [`ArchiveEnvelope`] atomically with private (`0600` on Unix) file permissions
/// without modifying the permissions of the destination directory.
pub fn write_archive(path: &Path, entries: Vec<Record>) -> anyhow::Result<ArchiveEnvelope> {
    let envelope = build_envelope(entries)?;
    let mut encoded = serde_json::to_string_pretty(&envelope)?;
    encoded.push('\n');
    paths::write_file_atomic_private(path, encoded.as_bytes(), false)?;
    Ok(envelope)
}

/// Read an archive from `path`, verifying schema version, count, and SHA-256 checksum.
pub fn read_archive(path: &Path) -> anyhow::Result<ArchiveEnvelope> {
    let raw = fs::read_to_string(path)?;
    let envelope: ArchiveEnvelope = serde_json::from_str(&raw)?;
    verify_envelope(&envelope)?;
    Ok(envelope)
}

/// Verify an already-parsed [`ArchiveEnvelope`] (schema version, count, and SHA-256 digest).
pub fn verify_envelope(envelope: &ArchiveEnvelope) -> anyhow::Result<()> {
    if envelope.schema_version != ARCHIVE_SCHEMA_VERSION {
        bail!(
            "Unsupported archive schema_version {}; expected {}",
            envelope.schema_version,
            ARCHIVE_SCHEMA_VERSION
        );
    }
    if envelope.entry_count != envelope.entries.len() {
        bail!(
            "Archive entry_count ({}) does not match entries length ({})",
            envelope.entry_count,
            envelope.entries.len()
        );
    }
    let expected = sha256_entries(&envelope.entries)?;
    if !envelope.sha256.eq_ignore_ascii_case(&expected) {
        bail!(
            "Archive checksum mismatch (expected {expected}, got {})",
            envelope.sha256
        );
    }
    Ok(())
}

/// Apply CLI provider and date-window filters to archived entries prior to import.
#[must_use]
pub fn filter_entries(
    entries: Vec<Record>,
    since: Option<NaiveDate>,
    until: Option<NaiveDate>,
    providers: &[String],
    tz: TimezoneMode,
) -> Vec<Record> {
    let provider_filtered: Vec<Record> = if providers.is_empty() {
        entries
    } else {
        entries
            .into_iter()
            .filter(|rec| {
                providers
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(rec.provider.as_ref()))
            })
            .collect()
    };
    rollup::filter_by_date_in(provider_filtered, since, until, tz)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{Cache, ImportResult};
    use std::borrow::Cow;
    use std::time::Duration;

    fn sample_record(provider: &str, ts: &str, msg: &str, cost: Option<f64>) -> Record {
        Record {
            timestamp: chrono::DateTime::parse_from_rfc3339(ts).unwrap().to_utc(),
            provider: Cow::Owned(provider.to_string()),
            model: Some("claude-sonnet-4-6".to_string()),
            input_tokens: 1_000,
            output_tokens: 250,
            cache_read_tokens: 100,
            cache_creation_tokens: 50,
            cache_creation_1h_tokens: 0,
            thinking_tokens: 0,
            cost_usd: cost,
            message_id: Some(msg.to_string()),
            request_id: None,
            session_id: Some("sess-1".to_string()),
        }
    }

    #[test]
    fn write_and_read_archive_roundtrips_and_sets_private_perms() {
        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("backup.json");
        let records = vec![
            sample_record("claude-code", "2026-03-01T10:00:00Z", "m1", Some(0.015)),
            sample_record("codex", "2026-03-02T11:00:00Z", "m2", None),
        ];

        let written = write_archive(&archive_path, records).unwrap();
        assert_eq!(written.schema_version, ARCHIVE_SCHEMA_VERSION);
        assert_eq!(written.entry_count, 2);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&archive_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = read_archive(&archive_path).unwrap();
        assert_eq!(loaded.entries.len(), 2);
        assert_eq!(loaded.sha256, written.sha256);
    }

    #[test]
    fn tampered_archive_checksum_or_count_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("backup.json");
        let records = vec![sample_record(
            "claude-code",
            "2026-03-01T10:00:00Z",
            "m1",
            Some(0.01),
        )];
        write_archive(&archive_path, records).unwrap();

        let mut tampered: ArchiveEnvelope =
            serde_json::from_str(&fs::read_to_string(&archive_path).unwrap()).unwrap();
        tampered.entries[0].output_tokens += 1;
        fs::write(
            &archive_path,
            serde_json::to_string_pretty(&tampered).unwrap(),
        )
        .unwrap();

        let err = read_archive(&archive_path).unwrap_err();
        assert!(err.to_string().contains("checksum mismatch"), "{err}");

        tampered.entry_count = 99;
        fs::write(
            &archive_path,
            serde_json::to_string_pretty(&tampered).unwrap(),
        )
        .unwrap();
        let err_count = read_archive(&archive_path).unwrap_err();
        assert!(err_count.to_string().contains("entry_count"), "{err_count}");
    }

    #[test]
    fn archive_dry_run_and_import_filter_respect_date_and_dedup() {
        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("backup.json");
        let db_path = dir.path().join("usage.db");
        let r1 = sample_record("claude-code", "2026-03-01T10:00:00Z", "m1", Some(0.01));
        let r2 = sample_record("codex", "2026-03-05T10:00:00Z", "m2", Some(0.02));
        write_archive(&archive_path, vec![r1, r2]).unwrap();

        let envelope = read_archive(&archive_path).unwrap();
        let filtered = filter_entries(
            envelope.entries,
            NaiveDate::from_ymd_opt(2026, 3, 2),
            None,
            &[],
            TimezoneMode::Utc,
        );
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].provider.as_ref(), "codex");

        let cache = Cache::open_writable_path(&db_path, Duration::from_secs(1)).unwrap();
        let preview = cache.preview_import_preserved(&filtered).unwrap();
        assert_eq!(
            preview,
            ImportResult {
                total: 1,
                imported: 1,
                skipped_duplicates: 0
            }
        );

        let res = cache
            .import_preserved_entries("archive:backup.json", &filtered)
            .unwrap();
        assert_eq!(res.imported, 1);

        let second_preview = cache.preview_import_preserved(&filtered).unwrap();
        assert_eq!(second_preview.imported, 0);
        assert_eq!(second_preview.skipped_duplicates, 1);
    }

    #[test]
    fn archive_export_preserves_shared_parent_permissions_and_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared_exports");
        fs::create_dir_all(&shared).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let archive_path = shared.join("out.tokemon.json");
        let r1 = sample_record("claude-code", "2026-03-01T10:00:00Z", "m1", Some(0.01));
        write_archive(&archive_path, vec![r1]).unwrap();
        let r2 = sample_record("codex", "2026-03-02T10:00:00Z", "m2", Some(0.02));
        write_archive(&archive_path, vec![r2]).unwrap();

        let env = read_archive(&archive_path).unwrap();
        assert_eq!(env.entries.len(), 1);
        assert_eq!(env.entries[0].provider.as_ref(), "codex");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let parent_mode = fs::metadata(&shared).unwrap().permissions().mode() & 0o777;
            assert_eq!(parent_mode, 0o755);
            let file_mode = fs::metadata(&archive_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
        }
    }
}
