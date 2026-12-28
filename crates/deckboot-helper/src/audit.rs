//! Crash-consistent structured JSONL audit logging and installed-image hash metadata.
//!
//! The log is separate from the installed helper so that uninstall is also auditable.
//! - SteamOS: /var/log/deckboot/audit.jsonl and /opt/deckboot/state/install_state.json
//! - Windows: %ProgramData% under DeckBootAudit and DeckBoot/state respectively.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use boot_config::VERSION;
use serde::{Deserialize, Serialize};

use crate::core::{HelperCore, sha256_hex};
use crate::fs_esp::sync_directory;
use crate::model::HelperError;
use crate::traits::{EspBackend, HelperPlatform, ServiceBackend};

/// Audit log filename inside `<state_dir>`.
pub const AUDIT_LOG_FILENAME: &str = "audit.jsonl";

/// Expected installed EFI SHA-256 metadata filename inside `<state_dir>`.
pub const INSTALL_STATE_FILENAME: &str = "install_state.json";

static ATOMIC_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Structured outcome classification for an audited Privileged Helper action.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
#[cfg_attr(target_os = "linux", zlink(rename_all = "snake_case"))]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    Started,
    Success,
    NoOp,
    Skipped,
    Blocked,
    Failed,
}

/// Single crash-consistent JSONL audit entry persisted in `<state_dir>/audit.jsonl`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct AuditRecord {
    pub timestamp: String,
    pub action: String,
    pub outcome: AuditOutcome,
    pub details: String,
    pub changes: Vec<String>,
}

/// Result returned by `ReadAuditLog` (Varlink/CLI/HelperCore).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct AuditLogReport {
    pub records: Vec<AuditRecord>,
    pub total_valid_records: u64,
    pub skipped_corrupt_lines: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct InstallStateMetadata {
    schema_version: u32,
    expected_efi_sha256: String,
    helper_version: String,
    updated_at: String,
}

/// Formats the current wall-clock time as UTC ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn utc_timestamp_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_unix_secs_utc(secs)
}

/// Formats Unix epoch seconds into `YYYY-MM-DDTHH:MM:SSZ` without external date crates.
#[must_use]
pub fn format_unix_secs_utc(unix_secs: u64) -> String {
    let days_since_epoch = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant's civil-from-days algorithm (Gregorian calendar).
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Refuse redirection out of the configured private helper storage.
pub(crate) fn check_private_path(path: &Path) -> Result<(), HelperError> {
    for item in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let meta = match fs::symlink_metadata(item) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(HelperError::StorageIo {
                    detail: format!("inspect {}: {e}", item.display()),
                });
            }
        };
        #[cfg(windows)]
        let redirected = std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0;
        #[cfg(not(windows))]
        let redirected = meta.file_type().is_symlink();
        if redirected {
            return Err(HelperError::StorageIo {
                detail: format!("refusing redirected helper path {}", item.display()),
            });
        }
    }
    Ok(())
}

/// Ensures `dir` exists with restricted permissions (`0700` on Unix when newly created).
pub(crate) fn ensure_private_dir(dir: &Path) -> Result<(), HelperError> {
    check_private_path(dir)?;
    if !dir.exists() {
        fs::create_dir_all(dir).map_err(|e| HelperError::StorageIo {
            detail: format!("failed to create directory {}: {e}", dir.display()),
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
                HelperError::StorageIo {
                    detail: format!("secure {}: {e}", dir.display()),
                }
            })?;
        }
    }
    Ok(())
}

/// Atomically writes `data` to `target` via create-new temp file -> `sync_all()` ->
/// read-back SHA-256 verification -> atomic `rename` -> parent directory `sync_all()`.
pub(crate) fn write_atomic_verified(target: &Path, data: &[u8]) -> Result<String, HelperError> {
    let parent = target.parent().ok_or_else(|| HelperError::StorageIo {
        detail: format!("path '{}' has no parent directory", target.display()),
    })?;
    ensure_private_dir(parent)?;

    if let Ok(meta) = fs::symlink_metadata(target)
        && meta.file_type().is_symlink()
    {
        return Err(HelperError::StorageIo {
            detail: format!("refusing to overwrite symlink at {}", target.display()),
        });
    }

    let expected_sha = sha256_hex(data);
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let seq = ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let write_res = (|| -> Result<(), HelperError> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| HelperError::StorageIo {
                detail: format!("failed to create temp file {}: {e}", tmp_path.display()),
            })?;
        f.write_all(data).map_err(|e| HelperError::StorageIo {
            detail: format!("failed to write temp file {}: {e}", tmp_path.display()),
        })?;
        f.sync_all().map_err(|e| HelperError::StorageIo {
            detail: format!("failed to fsync temp file {}: {e}", tmp_path.display()),
        })?;
        drop(f);

        let verify = fs::read(&tmp_path).map_err(|e| HelperError::StorageIo {
            detail: format!(
                "failed to read back temp file {} for verification: {e}",
                tmp_path.display()
            ),
        })?;
        let actual_sha = sha256_hex(&verify);
        if actual_sha != expected_sha {
            return Err(HelperError::IntegrityMismatch {
                detail: format!(
                    "read-back SHA-256 mismatch on {}: expected {expected_sha}, got {actual_sha}",
                    tmp_path.display()
                ),
            });
        }

        fs::rename(&tmp_path, target).map_err(|e| HelperError::StorageIo {
            detail: format!(
                "atomic rename {} -> {} failed: {e}",
                tmp_path.display(),
                target.display()
            ),
        })?;
        sync_directory(parent)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res?;
    Ok(expected_sha)
}

/// Appends one fsynced JSONL [`AuditRecord`] into `<state_dir>/audit.jsonl`.
///
/// If a prior crash left a partial line without a trailing newline, inserts a newline delimiter
/// before the new record so the appended record always parses cleanly as independent JSONL.
pub fn append_audit_record(
    state_dir: &Path,
    action: impl Into<String>,
    outcome: AuditOutcome,
    details: impl Into<String>,
    changes: Vec<String>,
) -> Result<AuditRecord, HelperError> {
    ensure_private_dir(state_dir)?;
    let log_path = state_dir.join(AUDIT_LOG_FILENAME);

    if let Ok(meta) = fs::symlink_metadata(&log_path)
        && meta.file_type().is_symlink()
    {
        return Err(HelperError::StorageIo {
            detail: format!("refusing to append to symlink {}", log_path.display()),
        });
    }

    let existed = log_path.exists();
    let needs_leading_newline = needs_newline_separator(&log_path)?;

    let record = AuditRecord {
        timestamp: utc_timestamp_now(),
        action: action.into(),
        outcome,
        details: details.into(),
        changes,
    };

    let mut line = serde_json::to_string(&record).map_err(|e| HelperError::StorageIo {
        detail: format!("failed to serialize audit record: {e}"),
    })?;
    line.push('\n');

    let mut payload = Vec::with_capacity(line.len() + usize::from(needs_leading_newline));
    if needs_leading_newline {
        payload.push(b'\n');
    }
    payload.extend_from_slice(line.as_bytes());

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| HelperError::StorageIo {
            detail: format!("failed to open {}: {e}", log_path.display()),
        })?;
    file.write_all(&payload)
        .map_err(|e| HelperError::StorageIo {
            detail: format!("failed to write {}: {e}", log_path.display()),
        })?;
    file.sync_all().map_err(|e| HelperError::StorageIo {
        detail: format!("failed to fsync {}: {e}", log_path.display()),
    })?;
    drop(file);

    if !existed {
        sync_directory(state_dir)?;
    }

    Ok(record)
}

fn needs_newline_separator(log_path: &Path) -> Result<bool, HelperError> {
    let mut file = match fs::File::open(log_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(HelperError::StorageIo {
                detail: format!("failed to inspect {}: {e}", log_path.display()),
            });
        }
    };
    let len = file
        .metadata()
        .map_err(|e| HelperError::StorageIo {
            detail: format!("failed to stat {}: {e}", log_path.display()),
        })?
        .len();
    if len == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))
        .map_err(|e| HelperError::StorageIo {
            detail: format!("failed to seek {}: {e}", log_path.display()),
        })?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)
        .map_err(|e| HelperError::StorageIo {
            detail: format!("failed to read tail byte of {}: {e}", log_path.display()),
        })?;
    Ok(last[0] != b'\n')
}

/// Reads structured JSONL records from `<state_dir>/audit.jsonl`, skipping any torn/corrupt lines
/// left by simulated crashes and optionally returning only the last `limit` records.
pub fn read_audit_records(
    state_dir: &Path,
    limit: Option<u32>,
) -> Result<AuditLogReport, HelperError> {
    let log_path = state_dir.join(AUDIT_LOG_FILENAME);
    check_private_path(&log_path)?;
    let raw = match fs::File::open(&log_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AuditLogReport {
                records: Vec::new(),
                total_valid_records: 0,
                skipped_corrupt_lines: 0,
            });
        }
        Err(e) => {
            return Err(HelperError::StorageIo {
                detail: format!("failed to read {}: {e}", log_path.display()),
            });
        }
    };

    // Parse individual byte lines so a truncated UTF-8 codepoint cannot hide older records.
    let mut records = std::collections::VecDeque::new();
    let mut skipped_corrupt_lines = 0u64;
    let mut total_valid_records = 0u64;
    let keep = limit.map_or(usize::MAX, |n| n as usize);
    for line in BufReader::new(raw).split(b'\n') {
        let line = line.map_err(|e| HelperError::StorageIo {
            detail: format!("failed to read {}: {e}", log_path.display()),
        })?;
        let trimmed = line.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_slice::<AuditRecord>(trimmed) {
            Ok(rec) => {
                total_valid_records += 1;
                if keep > 0 {
                    if records.len() == keep {
                        records.pop_front();
                    }
                    records.push_back(rec);
                }
            }
            Err(_) => skipped_corrupt_lines += 1,
        }
    }
    Ok(AuditLogReport {
        records: records.into(),
        total_valid_records,
        skipped_corrupt_lines,
    })
}

/// Atomically persists the expected installed `deckboot.efi` SHA-256 digest in `<state_dir>`.
pub fn save_expected_efi_sha256(state_dir: &Path, efi_sha256: &str) -> Result<(), HelperError> {
    let meta = InstallStateMetadata {
        schema_version: 1,
        expected_efi_sha256: efi_sha256.to_ascii_lowercase(),
        helper_version: VERSION.to_string(),
        updated_at: utc_timestamp_now(),
    };
    let bytes = serde_json::to_vec_pretty(&meta).map_err(|e| HelperError::StorageIo {
        detail: format!("failed to serialize install_state.json: {e}"),
    })?;
    let path = install_state_path(state_dir);
    let _ = write_atomic_verified(&path, &bytes)?;
    Ok(())
}

/// Reads the recorded expected `deckboot.efi` SHA-256 digest from `<state_dir>`, if present.
pub fn load_expected_efi_sha256(state_dir: &Path) -> Result<Option<String>, HelperError> {
    let path = install_state_path(state_dir);
    check_private_path(&path)?;
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(HelperError::StorageIo {
                detail: format!("failed to read {}: {e}", path.display()),
            });
        }
    };
    match serde_json::from_str::<InstallStateMetadata>(&raw) {
        Ok(meta)
            if meta.schema_version == 1
                && meta.expected_efi_sha256.len() == 64
                && meta
                    .expected_efi_sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit()) =>
        {
            Ok(Some(meta.expected_efi_sha256.to_ascii_lowercase()))
        }
        _ => Ok(None),
    }
}

/// Removes recorded `install_state.json` metadata when DeckBoot is uninstalled.
pub fn clear_expected_efi_sha256(state_dir: &Path) -> Result<(), HelperError> {
    let path = install_state_path(state_dir);
    check_private_path(&path)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(HelperError::StorageIo {
            detail: format!("failed to remove {}: {e}", path.display()),
        }),
    }
}

fn install_state_path(state_dir: &Path) -> PathBuf {
    state_dir.join(INSTALL_STATE_FILENAME)
}

pub(crate) struct AuditOperation {
    pub outcome: AuditOutcome,
    pub details: String,
    changes: Vec<String>,
    journal: Option<(PathBuf, String)>,
}

impl AuditOperation {
    // Each fsynced checkpoint identifies the write about to occur and the
    // already-observed changes. An interrupted request never claims success.
    pub fn intent(&self, step: impl AsRef<str>) -> Result<(), HelperError> {
        if let Some((dir, action)) = &self.journal {
            append_audit_record(
                dir,
                action,
                AuditOutcome::Started,
                format!("pending: {}", step.as_ref()),
                self.changes.clone(),
            )?;
        }
        Ok(())
    }

    pub fn record(&mut self, change: String) -> Result<(), HelperError> {
        self.changes.push(change);
        if let Some((dir, action)) = &self.journal {
            append_audit_record(
                dir,
                action,
                AuditOutcome::Started,
                "step recorded",
                self.changes.clone(),
            )?;
        }
        Ok(())
    }

    pub fn write_esp(
        &mut self,
        files: &impl EspBackend,
        esp: &crate::HostEspCandidate,
        name: &str,
        data: &[u8],
        hash: &str,
    ) -> Result<String, HelperError> {
        self.intent(format!("esp:write:{name}:sha256={hash}"))?;
        let result = files.atomic_write_deckboot_file(esp, name, data, hash);
        match &result {
            Ok(path) => self.record(format!("esp:write:{path}:sha256={hash}"))?,
            Err(_) => {
                // rename can have succeeded before the directory sync failed.
                // Report only what read-back proves, without asserting durability.
                let observed = match files.read_deckboot_file(esp, name) {
                    Ok(Some(bytes)) => format!("sha256={}", sha256_hex(&bytes)),
                    Ok(None) => "absent".into(),
                    Err(err) => format!("unknown:{err}"),
                };
                self.record(format!("esp:observed-after-error:{name}:{observed}"))?;
            }
        }
        result
    }
}

impl<P: HelperPlatform> HelperCore<P> {
    /// Serialize platform mutations across CLI, service, and guard processes. The durable
    /// start record also makes a crash before the final record observable.
    pub(crate) fn audited<T>(
        &self,
        action: &str,
        perform: impl FnOnce(&mut AuditOperation) -> Result<T, HelperError>,
    ) -> Result<T, HelperError> {
        let mut audit = AuditOperation {
            outcome: AuditOutcome::Success,
            details: format!("{action} completed"),
            changes: Vec::new(),
            journal: None,
        };
        let Some(dir) = self.platform().service().audit_dir() else {
            if P::GUARD_LOADER_PATH.is_some() {
                return Err(HelperError::ServiceIo {
                    detail: "audit directory unavailable".into(),
                });
            }
            return perform(&mut audit);
        };
        self.platform()
            .service()
            .prepare_mutation_storage(&dir, action)?;
        let lock_path = dir.join("mutation.lock");
        check_private_path(&lock_path)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| HelperError::StorageIo {
                detail: format!("open mutation lock: {e}"),
            })?;
        lock.try_lock().map_err(|e| HelperError::StorageIo {
            detail: format!("acquire mutation lock: {e}"),
        })?;
        append_audit_record(
            &dir,
            action,
            AuditOutcome::Started,
            "operation started",
            Vec::new(),
        )?;
        audit.journal = Some((dir.clone(), action.into()));
        let result = perform(&mut audit);
        if let Err(err) = &result {
            audit.outcome = match err {
                HelperError::ConfirmationRequired { .. }
                | HelperError::SnapshotCorrupted { .. } => AuditOutcome::Blocked,
                _ => AuditOutcome::Failed,
            };
            audit.details = err.to_string();
        }
        append_audit_record(&dir, action, audit.outcome, audit.details, audit.changes)?;
        result
    }
}
