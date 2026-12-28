//! Cross-platform Lightweight Boot Snapshot creation, verification, listing, and atomic rollback
//! (ADR-0002, ADR-0007, ADR-0008).
//!
//! Captures ONLY:
//! - UEFI NVRAM `BootOrder` and non-ephemeral `BootXXXX` entry metadata
//! - `<host_esp>/EFI/deckboot/deckboot.toml` (if present)
//! - `<host_esp>/EFI/deckboot/deckboot.efi` saved as `prev.efi`
//! - `manifest.json` with SHA-256 digests for tamper/corruption verification
//!
//! NEVER creates or restores whole `/esp` partition images.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use boot_config::boot_option::{
    EFI_GLOBAL_VARIABLE_GUID_STR, EFI_VARIABLE_NV_BS_RT, EfiLoadOption,
    append_file_path_node_bytes, encode_boot_order, format_boot_var_name,
};
use boot_config::{NVRAM_BOOT_LABEL, ROLLBACK_MARKER};
use serde::{Deserialize, Serialize};

use crate::audit::{AuditOperation, ensure_private_dir, utc_timestamp_now, write_atomic_verified};
use crate::core::{
    HelperCore, choose_deckboot_boot_slot, enumerate_boot_entries, read_boot_order,
    select_host_esp, sha256_hex, validate_config_toml, validate_uefi_pe32_plus,
};
use crate::device_path::build_gpt_hd_device_path;
use crate::fs_esp::sync_directory;
use crate::model::{
    DECKBOOT_CONFIG_FILENAME, DECKBOOT_EFI_FILENAME, DECKBOOT_EFI_UEFI_PATH, HelperError,
    MAX_CONFIG_BYTES, MAX_EFI_BYTES,
};
use crate::traits::{EspBackend, FirmwareBackend, HelperPlatform, HostProbe, ServiceBackend};

/// Current Boot Snapshot manifest schema version.
pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;

/// Filename for the snapshot metadata & SHA-256 manifest inside `<snapshots_dir>/<id>/`.
pub const SNAPSHOT_MANIFEST_FILENAME: &str = "manifest.json";

/// Filename for the backed-up `deckboot.efi` binary inside `<snapshots_dir>/<id>/`.
pub const SNAPSHOT_PREV_EFI_FILENAME: &str = "prev.efi";

/// Filename for the backed-up `deckboot.toml` configuration inside `<snapshots_dir>/<id>/`.
pub const SNAPSHOT_CONFIG_FILENAME: &str = "deckboot.toml";

const MAX_MANIFEST_BYTES: usize = 256 * 1024;
static SNAPSHOT_SEQ: AtomicU64 = AtomicU64::new(0);

/// Non-ephemeral `BootXXXX` Firmware Boot Entry captured inside a Boot Snapshot manifest.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct SnapshotBootEntry {
    pub boot_num: u16,
    pub active: bool,
    pub description: String,
    pub gpt_part_uuid: Option<String>,
    pub efi_file_path: Option<String>,
    pub is_deckboot: bool,
    pub raw_load_option_hex: String,
}

/// Complete on-disk manifest stored in `<snapshots_dir>/<snapshot_id>/manifest.json`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub schema_version: u32,
    pub snapshot_id: String,
    pub created_at: String,
    pub reason: String,
    pub host_esp_part_uuid: String,
    pub boot_order: Vec<u16>,
    pub deckboot_boot_num: Option<u16>,
    pub boot_entries: Vec<SnapshotBootEntry>,
    pub prev_efi_filename: String,
    pub prev_efi_sha256: String,
    pub prev_efi_size: u64,
    pub config_present: bool,
    pub config_sha256: Option<String>,
    pub config_size: Option<u64>,
}

/// Summary of one committed Boot Snapshot returned by create/list APIs.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct SnapshotSummary {
    pub snapshot_id: String,
    pub created_at: String,
    pub reason: String,
    pub host_esp_part_uuid: String,
    pub boot_order: Vec<u16>,
    pub deckboot_boot_num: Option<u16>,
    pub prev_efi_sha256: String,
    pub prev_efi_size: u64,
    pub config_present: bool,
    pub config_sha256: Option<String>,
    pub integrity_ok: bool,
    pub integrity_detail: Option<String>,
}

/// Wrapper struct returned by `ListSnapshots` (Varlink/CLI/HelperCore).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct SnapshotListReport {
    pub snapshots: Vec<SnapshotSummary>,
}

/// Result returned by [`HelperCore::rollback_snapshot`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct RollbackSnapshotReport {
    pub snapshot_id: String,
    pub restored_efi_path: String,
    pub restored_efi_sha256: String,
    pub restored_config: bool,
    pub restored_config_sha256: Option<String>,
    pub deckboot_boot_num: u16,
    pub boot_order: Vec<u16>,
}

const PENDING_ROLLBACK: &str = ".rollback-pending";

/// A durable redo record. The referenced committed snapshot contains all payloads.
/// Recovery requires explicit confirmation and never runs as a silent guard action.
fn pending_local_rollback<P: HelperPlatform>(
    core: &HelperCore<P>,
) -> Result<Option<String>, HelperError> {
    let Some(dir) = core.platform().service().snapshots_dir() else {
        return Ok(None);
    };
    crate::audit::check_private_path(&dir)?;
    let marker = dir.join(PENDING_ROLLBACK);
    if !marker.try_exists().map_err(|e| HelperError::StorageIo {
        detail: e.to_string(),
    })? {
        return Ok(None);
    }
    let bytes = read_regular_file_bounded(&marker, 96)
        .map_err(|detail| HelperError::StorageIo { detail })?;
    let id = String::from_utf8(bytes).map_err(|e| HelperError::StorageIo {
        detail: e.to_string(),
    })?;
    Ok(Some(id))
}

pub(crate) fn pending_rollback<P: HelperPlatform>(
    core: &HelperCore<P>,
    esp: Option<&crate::HostEspCandidate>,
) -> Result<Option<String>, HelperError> {
    let local = pending_local_rollback(core)?;
    if let Some(esp) = esp
        && let Some(marker) = core
            .platform()
            .esp()
            .read_deckboot_file(esp, ROLLBACK_MARKER)?
    {
        let id = std::str::from_utf8(&marker)
            .ok()
            .filter(|s| is_valid_snapshot_id(s))
            .ok_or_else(|| HelperError::StorageIo {
                detail: "invalid Host ESP rollback marker".into(),
            })?;
        if local.as_deref().is_some_and(|other| other != id) {
            return Err(HelperError::StorageIo {
                detail: "Host ESP and local rollback markers disagree".into(),
            });
        }
        return Ok(Some(id.into()));
    }
    Ok(local)
}

pub(crate) fn require_committed<P: HelperPlatform>(
    core: &HelperCore<P>,
    esp: &crate::HostEspCandidate,
) -> Result<(), HelperError> {
    if let Some(id) = pending_rollback(core, Some(esp))? {
        return Err(HelperError::ConfirmationRequired {
            detail: format!("Finish interrupted snapshot rollback {id} first"),
        });
    }
    Ok(())
}

fn clear_pending_rollback(dir: &Path) -> Result<(), HelperError> {
    fs::remove_file(dir.join(PENDING_ROLLBACK)).map_err(|e| HelperError::StorageIo {
        detail: format!("unable to finalize rollback: {e}"),
    })?;
    sync_directory(dir)
}

/// Creates a lightweight Boot Snapshot using crash-consistent atomic staging:
/// writes into `.tmp-<id>-<pid>/`, fsyncs and verifies SHA-256 hashes, atomically renames to
/// `<id>/`, and fsyncs the parent snapshots directory.
pub(crate) fn create_boot_snapshot<P: HelperPlatform>(
    core: &HelperCore<P>,
    reason: Option<String>,
    audit: &mut AuditOperation,
) -> Result<SnapshotSummary, HelperError> {
    let snapshots_dir = require_snapshots_dir(core)?;
    let candidates = core.platform().probe().probe_esp_candidates()?;
    let esp =
        select_host_esp(&candidates).map_err(|detail| HelperError::HostEspInvalid { detail })?;

    if pending_rollback(core, Some(&esp))?.is_some() {
        return Err(HelperError::StorageIo {
            detail: "finish the interrupted rollback before creating a new snapshot".into(),
        });
    }
    let prev_efi = match core
        .platform()
        .esp()
        .read_deckboot_file(&esp, DECKBOOT_EFI_FILENAME)?
    {
        Some(bytes) => bytes,
        None => {
            let err = HelperError::NotInstalled {
                detail: format!(
                    "{}/EFI/deckboot/{DECKBOOT_EFI_FILENAME} not found; cannot create Boot Snapshot",
                    esp.mount_path.trim_end_matches('/')
                ),
            };
            return Err(err);
        }
    };
    validate_uefi_pe32_plus(&prev_efi)?;
    let prev_efi_sha256 = sha256_hex(&prev_efi);
    if core.load_expected_efi_hash()?.as_deref() != Some(&prev_efi_sha256) {
        return Err(HelperError::IntegrityMismatch {
            detail: "cannot snapshot an unverified deckboot.efi (missing or different installation hash)".to_string(),
        });
    }

    let config_bytes = core
        .platform()
        .esp()
        .read_deckboot_file(&esp, DECKBOOT_CONFIG_FILENAME)?;
    let (config_present, config_sha256, config_size) = match &config_bytes {
        Some(bytes) => {
            let text = std::str::from_utf8(bytes).map_err(|_| HelperError::InvalidConfig {
                detail: "existing deckboot.toml is not valid UTF-8".to_string(),
            })?;
            validate_config_toml(text)?;
            (true, Some(sha256_hex(bytes)), Some(bytes.len() as u64))
        }
        None => (false, None, None),
    };

    let fw = core.platform().firmware();
    let entries = enumerate_boot_entries(fw, Some(&esp))?;
    let ephemeral_nums: Vec<u16> = entries
        .iter()
        .filter(|e| e.is_ephemeral)
        .map(|e| e.boot_num)
        .collect();
    let boot_order: Vec<u16> = read_boot_order(fw)?
        .into_iter()
        .filter(|n| !ephemeral_nums.contains(n))
        .collect();

    let mut snapshot_entries = Vec::new();
    let mut deckboot_boot_num = None;
    for entry in entries {
        if entry.is_ephemeral {
            continue;
        }
        if entry.is_deckboot && deckboot_boot_num.is_none() {
            deckboot_boot_num = Some(entry.boot_num);
        }
        let var_name = format_boot_var_name(entry.boot_num);
        if let Some(rec) = fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &var_name)? {
            snapshot_entries.push(SnapshotBootEntry {
                boot_num: entry.boot_num,
                active: entry.active,
                description: entry.description,
                gpt_part_uuid: entry.gpt_part_uuid,
                efi_file_path: entry.efi_file_path,
                is_deckboot: entry.is_deckboot,
                raw_load_option_hex: encode_hex(&rec.data),
            });
        }
    }

    let snapshot_id = generate_snapshot_id();
    let created_at = utc_timestamp_now();
    let clean_reason = reason
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| "manual".to_string());
    let host_esp_part_uuid = esp.part_uuid.clone().unwrap_or_default();

    let mut manifest = SnapshotManifest {
        schema_version: SNAPSHOT_SCHEMA_VERSION,
        snapshot_id: snapshot_id.clone(),
        created_at: created_at.clone(),
        reason: clean_reason.clone(),
        host_esp_part_uuid: host_esp_part_uuid.clone(),
        boot_order: boot_order.clone(),
        deckboot_boot_num,
        boot_entries: snapshot_entries,
        prev_efi_filename: SNAPSHOT_PREV_EFI_FILENAME.to_string(),
        prev_efi_sha256: prev_efi_sha256.clone(),
        prev_efi_size: prev_efi.len() as u64,
        config_present,
        config_sha256: config_sha256.clone(),
        config_size,
    };
    // Bind the ID shown to the user to all manifest fields (including BootOrder).
    let digest = manifest_digest(&manifest)?;
    let snapshot_id = format!("{snapshot_id}-{digest}");
    manifest.snapshot_id = snapshot_id.clone();
    let manifest_bytes =
        serde_json::to_vec_pretty(&manifest).map_err(|e| HelperError::StorageIo {
            detail: format!("failed to serialize snapshot manifest: {e}"),
        })?;

    if manifest_bytes.len() > MAX_MANIFEST_BYTES || !is_valid_snapshot_id(&snapshot_id) {
        return Err(HelperError::StorageIo {
            detail: "snapshot metadata exceeds the supported size".to_string(),
        });
    }
    ensure_private_dir(&snapshots_dir)?;
    let staging_dir = snapshots_dir.join(format!(".tmp-{snapshot_id}-{}", std::process::id()));
    let final_dir = snapshots_dir.join(&snapshot_id);

    let stage_result = (|| -> Result<(), HelperError> {
        fs::create_dir(&staging_dir).map_err(|e| HelperError::StorageIo {
            detail: format!(
                "failed to create snapshot staging dir {}: {e}",
                staging_dir.display()
            ),
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&staging_dir, fs::Permissions::from_mode(0o700));
        }

        // Write & verify prev.efi
        write_and_verify_staged_file(
            &staging_dir.join(SNAPSHOT_PREV_EFI_FILENAME),
            &prev_efi,
            &prev_efi_sha256,
        )?;

        // Write & verify optional deckboot.toml
        if let (Some(bytes), Some(expected_sha)) = (&config_bytes, &config_sha256) {
            write_and_verify_staged_file(
                &staging_dir.join(SNAPSHOT_CONFIG_FILENAME),
                bytes,
                expected_sha,
            )?;
        }

        // Write & verify manifest.json
        let manifest_sha = sha256_hex(&manifest_bytes);
        let manifest_path = staging_dir.join(SNAPSHOT_MANIFEST_FILENAME);
        write_and_verify_staged_file(&manifest_path, &manifest_bytes, &manifest_sha)?;

        // Re-parse staged manifest to ensure JSON structural validity before publish
        let reparsed: SnapshotManifest = serde_json::from_slice(&manifest_bytes).map_err(|e| {
            HelperError::IntegrityMismatch {
                detail: format!("staged manifest re-parse failed: {e}"),
            }
        })?;
        if reparsed.snapshot_id != snapshot_id {
            return Err(HelperError::IntegrityMismatch {
                detail: "staged manifest snapshot_id mismatch".to_string(),
            });
        }

        sync_directory(&staging_dir)?;

        audit.intent(format!("snapshot:create:{snapshot_id}"))?;
        fs::rename(&staging_dir, &final_dir).map_err(|e| HelperError::StorageIo {
            detail: format!(
                "atomic publish {} -> {} failed: {e}",
                staging_dir.display(),
                final_dir.display()
            ),
        })?;
        audit.record(format!("snapshot:create:{snapshot_id}"))?;
        sync_directory(&snapshots_dir)?;
        Ok(())
    })();

    if let Err(err) = stage_result {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    audit.details = format!("Created {snapshot_id}, prev.efi SHA-256 {prev_efi_sha256}");
    Ok(SnapshotSummary {
        snapshot_id,
        created_at,
        reason: clean_reason,
        host_esp_part_uuid,
        boot_order,
        deckboot_boot_num,
        prev_efi_sha256,
        prev_efi_size: prev_efi.len() as u64,
        config_present,
        config_sha256,
        integrity_ok: true,
        integrity_detail: None,
    })
}

/// Lists all committed Boot Snapshots in `<snapshots_dir>`, strictly ignoring incomplete
/// `.tmp-*` staging directories left behind by simulated power loss or crashes.
pub fn list_boot_snapshots<P: HelperPlatform>(
    core: &HelperCore<P>,
) -> Result<SnapshotListReport, HelperError> {
    let Some(snapshots_dir) = core.platform().service().snapshots_dir() else {
        return Ok(SnapshotListReport {
            snapshots: Vec::new(),
        });
    };
    crate::audit::check_private_path(&snapshots_dir)?;
    let entries = match fs::read_dir(&snapshots_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SnapshotListReport {
                snapshots: Vec::new(),
            });
        }
        Err(e) => {
            return Err(HelperError::StorageIo {
                detail: format!("failed to list {}: {e}", snapshots_dir.display()),
            });
        }
    };

    let mut summaries = Vec::new();
    for entry in entries.flatten() {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        // Strictly ignore hidden entries & incomplete `.tmp-*` crash-leftover staging dirs!
        if name.starts_with('.') || !is_valid_snapshot_id(name) {
            continue;
        }
        let dir_path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&dir_path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }

        let manifest_path = dir_path.join(SNAPSHOT_MANIFEST_FILENAME);
        let Ok(raw_manifest) = read_regular_file_bounded(&manifest_path, MAX_MANIFEST_BYTES) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<SnapshotManifest>(&raw_manifest) else {
            continue;
        };

        let (integrity_ok, integrity_detail) = match verify_snapshot_dir(&dir_path, &manifest, name)
        {
            Ok(_) => (true, None),
            Err(reason) => (false, Some(reason)),
        };

        summaries.push(SnapshotSummary {
            snapshot_id: manifest.snapshot_id,
            created_at: manifest.created_at,
            reason: manifest.reason,
            host_esp_part_uuid: manifest.host_esp_part_uuid,
            boot_order: manifest.boot_order,
            deckboot_boot_num: manifest.deckboot_boot_num,
            prev_efi_sha256: manifest.prev_efi_sha256,
            prev_efi_size: manifest.prev_efi_size,
            config_present: manifest.config_present,
            config_sha256: manifest.config_sha256,
            integrity_ok,
            integrity_detail,
        });
    }

    // Newest snapshots first (deterministic descending order by timestamp, then id).
    summaries.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.snapshot_id.cmp(&a.snapshot_id))
    });

    Ok(SnapshotListReport {
        snapshots: summaries,
    })
}

/// Atomically rolls back `prev.efi`, `deckboot.toml`, `DeckBoot` NVRAM entry, and `BootOrder`
/// from a verified Boot Snapshot.
///
/// Strictly requires `confirmed == true` and verifies manifest + SHA-256 + PE32+ validity
/// BEFORE mutating any Host ESP file or UEFI NVRAM variable.
pub(crate) fn rollback_boot_snapshot<P: HelperPlatform>(
    core: &HelperCore<P>,
    snapshot_id: &str,
    confirmed: bool,
    audit: &mut AuditOperation,
) -> Result<RollbackSnapshotReport, HelperError> {
    if !confirmed {
        return Err(HelperError::ConfirmationRequired {
            detail: format!(
                "rolling back Boot Snapshot '{snapshot_id}' requires explicit user confirmation (confirmed=true)"
            ),
        });
    }

    if !is_valid_snapshot_id(snapshot_id) {
        return Err(HelperError::SnapshotNotFound {
            snapshot_id: snapshot_id.to_string(),
        });
    }

    let snapshots_dir = require_snapshots_dir(core)?;
    crate::audit::check_private_path(&snapshots_dir)?;
    let snap_dir = snapshots_dir.join(snapshot_id);
    match fs::symlink_metadata(&snap_dir) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        _ => {
            return Err(HelperError::SnapshotNotFound {
                snapshot_id: snapshot_id.to_string(),
            });
        }
    }

    // --- Pre-mutation verification: MUST pass completely BEFORE any ESP or NVRAM write! ---
    let manifest_path = snap_dir.join(SNAPSHOT_MANIFEST_FILENAME);
    let manifest_raw =
        read_regular_file_bounded(&manifest_path, MAX_MANIFEST_BYTES).map_err(|e| {
            HelperError::SnapshotCorrupted {
                snapshot_id: snapshot_id.to_string(),
                detail: format!("failed to read {SNAPSHOT_MANIFEST_FILENAME}: {e}"),
            }
        })?;

    let manifest: SnapshotManifest =
        serde_json::from_slice(&manifest_raw).map_err(|e| HelperError::SnapshotCorrupted {
            snapshot_id: snapshot_id.to_string(),
            detail: format!("invalid {SNAPSHOT_MANIFEST_FILENAME} JSON: {e}"),
        })?;

    let mut verified = match verify_snapshot_dir(&snap_dir, &manifest, snapshot_id) {
        Ok(v) => v,
        Err(detail) => {
            return Err(HelperError::SnapshotCorrupted {
                snapshot_id: snapshot_id.to_string(),
                detail,
            });
        }
    };

    // Validate Host ESP before writing anything.
    let candidates = core.platform().probe().probe_esp_candidates()?;
    let esp =
        select_host_esp(&candidates).map_err(|detail| HelperError::HostEspInvalid { detail })?;

    if !esp
        .part_uuid
        .as_deref()
        .is_some_and(|uuid| uuid.eq_ignore_ascii_case(&manifest.host_esp_part_uuid))
    {
        return Err(HelperError::HostEspInvalid {
            detail: "snapshot belongs to a different Host ESP".to_string(),
        });
    }

    // --- Safe NVRAM restore: DeckBoot BootXXXX entry + BootOrder ---
    let fw = core.platform().firmware();
    let current_entries = enumerate_boot_entries(fw, Some(&esp))?;
    let existing_nums = fw.list_boot_vars()?;

    // A saved Boot number may have been recycled since the snapshot.
    let current = current_entries.iter().find(|e| e.is_deckboot);
    let current_order = read_boot_order(fw)?;
    let boot_next = crate::diagnostics::read_boot_next(fw)?;
    let deckboot_boot_num = if let Some(entry) = current {
        entry.boot_num
    } else if let Some(saved) = manifest.deckboot_boot_num
        && !(0x2000..=0x2FFF).contains(&saved)
        && !existing_nums.contains(&saved)
        && !current_order.contains(&saved)
        && boot_next != Some(saved)
        && fw
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &format_boot_var_name(saved))?
            .is_none()
    {
        saved
    } else {
        choose_deckboot_boot_slot(fw, &existing_nums)?
    };

    // Always regenerate the canonical load option from the current Host ESP geometry.
    let encoded_deckboot_opt = {
        let part_uuid = esp
            .part_uuid
            .as_deref()
            .ok_or_else(|| HelperError::HostEspInvalid {
                detail: "validated Host ESP missing GPT part_uuid".to_string(),
            })?;
        let hd_dp = build_gpt_hd_device_path(
            esp.partition_number,
            esp.partition_start_lba,
            esp.partition_size_lba,
            part_uuid,
        )?;
        let fp = append_file_path_node_bytes(&hd_dp, DECKBOOT_EFI_UEFI_PATH).map_err(|e| {
            HelperError::FirmwareIo {
                detail: format!("failed to build DeckBoot DevicePath during rollback: {e:?}"),
            }
        })?;
        EfiLoadOption::new_active(NVRAM_BOOT_LABEL, fp, Vec::new())
            .encode()
            .map_err(|e| HelperError::FirmwareIo {
                detail: format!("failed to encode DeckBoot EFI_LOAD_OPTION: {e:?}"),
            })?
    };

    let db_var_name = format_boot_var_name(deckboot_boot_num);
    let old_entry = fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &db_var_name)?;
    if old_entry.is_some() && current.is_none() {
        return Err(HelperError::FirmwareIo {
            detail: format!("{db_var_name} is now occupied"),
        });
    }
    let old_order = fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootOrder")?;
    let mut valid_non_ephemeral = existing_nums;
    valid_non_ephemeral.retain(|n| {
        !current_entries
            .iter()
            .any(|e| e.boot_num == *n && e.is_ephemeral)
    });
    valid_non_ephemeral.push(deckboot_boot_num);

    // A slot can now refer to a different loader. Retain the current relative
    // order of native entries instead of granting that loader a saved priority.
    let mut reassigned = false;
    for &num in &manifest.boot_order {
        if Some(num) == manifest.deckboot_boot_num || !valid_non_ephemeral.contains(&num) {
            continue;
        }
        let saved = manifest
            .boot_entries
            .iter()
            .find(|entry| entry.boot_num == num);
        let live = fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &format_boot_var_name(num))?;
        if !saved
            .zip(live)
            .is_some_and(|(entry, rec)| entry.raw_load_option_hex == encode_hex(&rec.data))
        {
            reassigned = true;
            break;
        }
    }
    let mut new_order = Vec::new();
    for &saved_num in &manifest.boot_order {
        if reassigned && Some(saved_num) != manifest.deckboot_boot_num {
            continue;
        }
        let num = if Some(saved_num) == manifest.deckboot_boot_num {
            deckboot_boot_num
        } else {
            saved_num
        };
        if valid_non_ephemeral.contains(&num) && !new_order.contains(&num) {
            new_order.push(num);
        }
    }
    if !new_order.contains(&deckboot_boot_num) {
        new_order.insert(0, deckboot_boot_num);
    }
    for num in current_order {
        if valid_non_ephemeral.contains(&num) && !new_order.contains(&num) {
            new_order.push(num);
        }
    }

    let files = core.platform().esp();
    let old_efi = files.read_deckboot_file(&esp, DECKBOOT_EFI_FILENAME)?;
    let old_config = files.read_deckboot_file(&esp, DECKBOOT_CONFIG_FILENAME)?;
    let old_hash = core.load_expected_efi_hash()?;
    // Registration reflects the service installed now, not at snapshot time.
    // Preserve an absent configuration and other systems' registrations.
    if let Some(bytes) = &mut verified.config_bytes {
        let text = std::str::from_utf8(bytes).map_err(|e| HelperError::InvalidConfig {
            detail: e.to_string(),
        })?;
        let enabled = core.platform().service().is_boot_guard_enabled()?;
        let live = old_config
            .as_deref()
            .and_then(|raw| std::str::from_utf8(raw).ok())
            .filter(|text| crate::core::validate_config_toml(text).is_ok())
            .and_then(|text| boot_config::BootConfig::from_toml_str(text).ok());
        let live_targets = live
            .as_ref()
            .map(|config| config.boot_guard_targets.as_slice());
        *bytes =
            crate::boot_guard::guard_config::<P>(&esp, text, enabled, live_targets)?.into_bytes();
    }
    let restored_config = verified.config_bytes.is_some();
    let restored_config_sha256 = verified.config_bytes.as_deref().map(sha256_hex);

    let pending = pending_rollback(core, Some(&esp))?;
    if pending.as_deref().is_some_and(|other| other != snapshot_id) {
        return Err(HelperError::ConfirmationRequired {
            detail: "confirm the original interrupted rollback first".into(),
        });
    }
    audit.intent(format!("snapshot:pending:{snapshot_id}"))?;
    write_atomic_verified(
        &snapshots_dir.join(PENDING_ROLLBACK),
        snapshot_id.as_bytes(),
    )?;
    audit.record(format!("snapshot:pending:{snapshot_id}"))?;
    // The firmware must see the durable marker before either file can be replaced.
    // A confirmed retry keeps the original marker in place throughout recovery.
    if files.read_deckboot_file(&esp, ROLLBACK_MARKER)?.is_none() {
        audit.write_esp(
            files,
            &esp,
            ROLLBACK_MARKER,
            snapshot_id.as_bytes(),
            &sha256_hex(snapshot_id.as_bytes()),
        )?;
    }
    if files.read_deckboot_file(&esp, ROLLBACK_MARKER)?.as_deref() != Some(snapshot_id.as_bytes()) {
        return Err(HelperError::StorageIo {
            detail: "cannot verify Host ESP rollback marker".into(),
        });
    }

    // Capture all preimages and finish validation before the first replacement. Re-read on
    // error because a backend may fail its final fsync after the file was renamed.
    let apply = (|| -> Result<String, HelperError> {
        let restored_efi_path = audit.write_esp(
            files,
            &esp,
            DECKBOOT_EFI_FILENAME,
            &verified.prev_efi_bytes,
            &manifest.prev_efi_sha256,
        )?;
        if let (Some(data), Some(hash)) = (&verified.config_bytes, &restored_config_sha256) {
            audit.write_esp(files, &esp, DECKBOOT_CONFIG_FILENAME, data, hash)?;
        } else if old_config.is_some() {
            audit.intent("esp:remove:deckboot.toml")?;
            files.remove_deckboot_file(&esp, DECKBOOT_CONFIG_FILENAME)?;
            audit.record(format!("esp:remove:{DECKBOOT_CONFIG_FILENAME}"))?;
        }
        if fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &db_var_name)? != old_entry {
            return Err(HelperError::FirmwareIo {
                detail: format!("{db_var_name} changed during rollback"),
            });
        }
        audit.intent(format!("nvram:write:{db_var_name}"))?;
        fw.write_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            &db_var_name,
            EFI_VARIABLE_NV_BS_RT,
            &encoded_deckboot_opt,
        )?;
        audit.record(format!("nvram:restore:{db_var_name}"))?;
        audit.intent("nvram:write:BootOrder")?;
        fw.write_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "BootOrder",
            EFI_VARIABLE_NV_BS_RT,
            &encode_boot_order(&new_order),
        )?;
        audit.record(format!("nvram:restore:BootOrder={new_order:?}"))?;
        if files
            .read_deckboot_file(&esp, DECKBOOT_EFI_FILENAME)?
            .as_deref()
            != Some(verified.prev_efi_bytes.as_slice())
            || files.read_deckboot_file(&esp, DECKBOOT_CONFIG_FILENAME)? != verified.config_bytes
            || read_boot_order(fw)? != new_order
            || !fw
                .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &db_var_name)?
                .is_some_and(|entry| entry.data == encoded_deckboot_opt)
        {
            return Err(HelperError::IntegrityMismatch {
                detail: "could not verify rollback files and firmware".into(),
            });
        }
        audit.intent("state:write:install_state.json")?;
        core.save_expected_efi_hash(&manifest.prev_efi_sha256)?;
        audit.record(format!(
            "state:write:install_state.json:sha256={}",
            manifest.prev_efi_sha256
        ))?;
        Ok(restored_efi_path)
    })();
    let restored_efi_path = match apply {
        Ok(path) => path,
        Err(err) => {
            let restore_var = |name: &str,
                               before: &Option<crate::EfiVarRecord>,
                               applied: &[u8]|
             -> Result<(), HelperError> {
                let now = fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, name)?;
                if &now == before || now.as_ref().is_none_or(|r| r.data != applied) {
                    return Ok(());
                }
                match before {
                    Some(rec) => fw.write_var(
                        EFI_GLOBAL_VARIABLE_GUID_STR,
                        name,
                        rec.attributes,
                        &rec.data,
                    ),
                    None => fw.delete_var(EFI_GLOBAL_VARIABLE_GUID_STR, name),
                }
            };
            let restore_file = |name: &str, before: &Option<Vec<u8>>| -> Result<(), HelperError> {
                if &files.read_deckboot_file(&esp, name)? == before {
                    return Ok(());
                }
                match before {
                    Some(data) => files
                        .atomic_write_deckboot_file(&esp, name, data, &sha256_hex(data))
                        .map(|_| ()),
                    None => files.remove_deckboot_file(&esp, name),
                }
            };
            let undo_hash = || -> Result<(), HelperError> {
                if core.load_expected_efi_hash()? == old_hash {
                    return Ok(());
                }
                match old_hash.as_deref() {
                    Some(hash) => core.save_expected_efi_hash(hash),
                    None => core.clear_expected_efi_hash(),
                }
            };
            // Preserve the ability to compensate even if the audit disk itself failed.
            let _ = audit.intent("rollback:compensate");
            let failures: Vec<String> = [
                restore_var("BootOrder", &old_order, &encode_boot_order(&new_order)),
                restore_var(&db_var_name, &old_entry, &encoded_deckboot_opt),
                restore_file(DECKBOOT_CONFIG_FILENAME, &old_config),
                restore_file(DECKBOOT_EFI_FILENAME, &old_efi),
                undo_hash(),
            ]
            .into_iter()
            .filter_map(|res| res.err().map(|e| e.to_string()))
            .collect();
            let err = if failures.is_empty() {
                if let Some(id) = pending {
                    write_atomic_verified(&snapshots_dir.join(PENDING_ROLLBACK), id.as_bytes())?;
                } else {
                    clear_pending_rollback(&snapshots_dir)?;
                    files.remove_deckboot_file(&esp, ROLLBACK_MARKER)?;
                }
                audit.record("rollback:reverted".into())?;
                err
            } else {
                HelperError::StorageIo {
                    detail: format!(
                        "{err}; rollback recovery incomplete: {}",
                        failures.join(", ")
                    ),
                }
            };
            return Err(err);
        }
    };

    audit.intent("rollback:commit:clear-pending")?;
    clear_pending_rollback(&snapshots_dir)?;
    files.remove_deckboot_file(&esp, ROLLBACK_MARKER)?;
    audit.record(format!("esp:remove:{ROLLBACK_MARKER}"))?;

    audit.details = format!("Restored {snapshot_id}");
    Ok(RollbackSnapshotReport {
        snapshot_id: snapshot_id.to_string(),
        restored_efi_path,
        restored_efi_sha256: manifest.prev_efi_sha256,
        restored_config,
        restored_config_sha256,
        deckboot_boot_num,
        boot_order: new_order,
    })
}

struct VerifiedSnapshotPayload {
    prev_efi_bytes: Vec<u8>,
    config_bytes: Option<Vec<u8>>,
}

fn manifest_digest(manifest: &SnapshotManifest) -> Result<String, HelperError> {
    serde_json::to_vec(manifest)
        .map(|bytes| sha256_hex(&bytes))
        .map_err(|e| HelperError::StorageIo {
            detail: format!("failed to hash snapshot manifest: {e}"),
        })
}

fn verify_snapshot_dir(
    snap_dir: &Path,
    manifest: &SnapshotManifest,
    expected_id: &str,
) -> Result<VerifiedSnapshotPayload, String> {
    if manifest.schema_version != SNAPSHOT_SCHEMA_VERSION {
        return Err(format!(
            "unsupported snapshot schema_version {} (expected {SNAPSHOT_SCHEMA_VERSION})",
            manifest.schema_version
        ));
    }
    if manifest.snapshot_id != expected_id {
        return Err(format!(
            "manifest snapshot_id '{}' does not match directory '{expected_id}'",
            manifest.snapshot_id
        ));
    }
    let (base, expected_digest) = expected_id
        .rsplit_once('-')
        .ok_or("missing manifest digest")?;
    let mut unsigned = manifest.clone();
    unsigned.snapshot_id = base.to_string();
    if manifest_digest(&unsigned).map_err(|e| e.to_string())? != expected_digest {
        return Err("snapshot manifest SHA-256 mismatch".to_string());
    }
    if manifest.prev_efi_filename != SNAPSHOT_PREV_EFI_FILENAME {
        return Err(format!(
            "invalid prev_efi_filename '{}' (expected {SNAPSHOT_PREV_EFI_FILENAME})",
            manifest.prev_efi_filename
        ));
    }

    let prev_path = snap_dir.join(SNAPSHOT_PREV_EFI_FILENAME);
    let prev_efi_bytes = read_regular_file_bounded(&prev_path, MAX_EFI_BYTES)
        .map_err(|e| format!("failed to read {SNAPSHOT_PREV_EFI_FILENAME}: {e}"))?;
    if manifest.prev_efi_size != prev_efi_bytes.len() as u64 {
        return Err("snapshot EFI size mismatch".to_string());
    }
    let actual_efi_sha = sha256_hex(&prev_efi_bytes);
    if !actual_efi_sha.eq_ignore_ascii_case(&manifest.prev_efi_sha256) {
        return Err(format!(
            "{SNAPSHOT_PREV_EFI_FILENAME} SHA-256 mismatch: expected {}, got {actual_efi_sha}",
            manifest.prev_efi_sha256
        ));
    }
    validate_uefi_pe32_plus(&prev_efi_bytes)
        .map_err(|e| format!("{SNAPSHOT_PREV_EFI_FILENAME} failed PE32+ validation: {e}"))?;

    let config_bytes = if manifest.config_present {
        let expected_cfg_sha = manifest.config_sha256.as_deref().ok_or_else(|| {
            "manifest sets config_present=true but omits config_sha256".to_string()
        })?;
        let cfg_path = snap_dir.join(SNAPSHOT_CONFIG_FILENAME);
        let bytes = read_regular_file_bounded(&cfg_path, MAX_CONFIG_BYTES)
            .map_err(|e| format!("failed to read {SNAPSHOT_CONFIG_FILENAME}: {e}"))?;
        if manifest.config_size != Some(bytes.len() as u64) {
            return Err("snapshot configuration size mismatch".to_string());
        }
        let actual_cfg_sha = sha256_hex(&bytes);
        if !actual_cfg_sha.eq_ignore_ascii_case(expected_cfg_sha) {
            return Err(format!(
                "{SNAPSHOT_CONFIG_FILENAME} SHA-256 mismatch: expected {expected_cfg_sha}, got {actual_cfg_sha}"
            ));
        }
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| format!("{SNAPSHOT_CONFIG_FILENAME} is not valid UTF-8"))?;
        validate_config_toml(text)
            .map_err(|e| format!("{SNAPSHOT_CONFIG_FILENAME} failed TOML validation: {e}"))?;
        Some(bytes)
    } else {
        None
    };

    Ok(VerifiedSnapshotPayload {
        prev_efi_bytes,
        config_bytes,
    })
}

fn require_snapshots_dir<P: HelperPlatform>(core: &HelperCore<P>) -> Result<PathBuf, HelperError> {
    core.platform()
        .service()
        .snapshots_dir()
        .ok_or_else(|| HelperError::ServiceIo {
            detail: "service backend does not expose a persistent snapshots directory".to_string(),
        })
}

fn generate_snapshot_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = SNAPSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("snap-{millis}-{seq:04}")
}

fn is_valid_snapshot_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && !id.starts_with('.')
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn write_and_verify_staged_file(
    path: &Path,
    data: &[u8],
    expected_sha256: &str,
) -> Result<(), HelperError> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| HelperError::StorageIo {
            detail: format!("failed to create staged file {}: {e}", path.display()),
        })?;
    f.write_all(data).map_err(|e| HelperError::StorageIo {
        detail: format!("failed to write staged file {}: {e}", path.display()),
    })?;
    f.sync_all().map_err(|e| HelperError::StorageIo {
        detail: format!("failed to fsync staged file {}: {e}", path.display()),
    })?;
    drop(f);

    let verify = fs::read(path).map_err(|e| HelperError::StorageIo {
        detail: format!("failed to read back staged file {}: {e}", path.display()),
    })?;
    let actual_sha = sha256_hex(&verify);
    if !actual_sha.eq_ignore_ascii_case(expected_sha256) {
        return Err(HelperError::IntegrityMismatch {
            detail: format!(
                "staged snapshot file {} SHA-256 mismatch: expected {expected_sha256}, got {actual_sha}",
                path.display()
            ),
        });
    }
    Ok(())
}

fn read_regular_file_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing to follow symlink {}", path.display()));
    }
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > max_bytes as u64 {
        return Err(format!(
            "{} exceeds maximum size ({} > {max_bytes} bytes)",
            path.display(),
            meta.len()
        ));
    }
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() > max_bytes {
        return Err(format!("{} exceeded {max_bytes} byte cap", path.display()));
    }
    Ok(buf)
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
