//! Cross-platform EFI Health Diagnostic Engine (ADR-0001, ADR-0002, ADR-0005, ADR-0007).
//!
//! Strictly classifies every health finding into:
//! - [`DiagnosticRisk::AutoHealable`] (3 low-risk own-entry items eligible for silent Boot Guard)
//! - [`DiagnosticRisk::RequiresConfirmation`] (5 high-risk items: report-only, NEVER auto-healed!)

use boot_config::boot_option::{EFI_GLOBAL_VARIABLE_GUID_STR, decode_boot_next};
use boot_config::state::BootLoopState;
use serde::{Deserialize, Serialize};

use crate::core::{
    HelperCore, enumerate_boot_entries, is_forbidden_efi_mount, is_steamos_ab_slot_device,
    is_steamos_ab_slot_label, normalize_mount_path, read_boot_handoff, read_boot_order,
    read_secure_boot_state, select_host_esp, sha256_hex, validate_uefi_pe32_plus,
};
use crate::model::{
    BootHandoffSummary, DECKBOOT_EFI_FILENAME, DECKBOOT_STATE_FILENAME, HelperError,
    HostEspCandidate, HostEspInfo, MIN_ESP_FREE_BYTES, SecureBootState,
};
use crate::traits::{EspBackend, FirmwareBackend, HelperPlatform, HostProbe};

/// Relative Host ESP path to SteamOS's Stage-1 OS Loader (`steamcl.efi`).
pub const STEAMOS_LOADER_REL_PATH: &str = "EFI/steamos/steamcl.efi";

/// Canonical UEFI backslash path to SteamOS's Stage-1 OS Loader (`steamcl.efi`).
pub const STEAMOS_LOADER_UEFI_PATH: &str = "\\EFI\\steamos\\steamcl.efi";

/// Canonical one-click confirmed repair identifier for missing SteamOS Firmware Boot Entry.
pub const REPAIR_ACTION_STEAMOS_ENTRY: &str = "repair_steamos_entry";

/// Risk classification enforcing ADR-0007 silent self-healing boundaries.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
#[cfg_attr(target_os = "linux", zlink(rename_all = "snake_case"))]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticRisk {
    /// Low-risk own-entry issue: eligible for silent Boot Guard self-healing.
    AutoHealable,
    /// High-risk issue: report-only in diagnostics and NEVER silently healed.
    RequiresConfirmation,
}

/// Specific EFI health diagnostic finding codes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
#[cfg_attr(target_os = "linux", zlink(rename_all = "snake_case"))]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticCode {
    // --- Low-risk (`AutoHealable`) own-entry checks ---
    /// `DeckBoot` Firmware Boot Entry exists and binary is intact, but not first in `BootOrder`.
    BootOrderHijacked,
    /// `DeckBoot` Firmware Boot Entry is missing from NVRAM while `deckboot.efi` is intact on Host ESP.
    DeckBootEntryMissing,
    /// Leftover Ephemeral Boot Slot (`DeckBoot-Temp` / magic) or stale `BootNext` pointing to it.
    StaleEphemeralBootSlot,

    // --- High-risk (`RequiresConfirmation`) checks — NEVER silently healed ---
    /// SteamOS `steamcl.efi` Firmware Boot Entry is missing from NVRAM.
    SteamosEntryMissing,
    SteamosLoaderMissingOrCorrupt,
    SteamosLoaderUnreadable,
    AbSlotUnreadable,
    /// `<host_esp>/EFI/deckboot/deckboot.efi` is missing, fails PE32+ validation, or mismatches recorded SHA-256.
    DeckBootEfiMissingOrCorrupt,
    /// UEFI Secure Boot is enabled (`SecureBoot == 1`), unsupported by DeckBoot v1.
    SecureBootEnabled,
    SecureBootUnknown,
    HostEspUnavailable,
    /// Host ESP available free space is below the safety budget (`MIN_ESP_FREE_BYTES`).
    EspLowSpace,
    /// DeckBoot files or NVRAM entry detected inside forbidden `/efi` or A/B Slot EFI (`efi-A` / `efi-B`).
    MisinstalledOnAbSlotEfi,
    /// An interrupted multi-file rollback needs a confirmed retry.
    SnapshotRollbackInterrupted,
}

/// Single diagnostic finding emitted by [`run_efi_diagnostics`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct DiagnosticFinding {
    pub code: DiagnosticCode,
    pub risk: DiagnosticRisk,
    pub summary: String,
    pub detail: String,
    pub repair_action: Option<String>,
    pub repair_available: bool,
}

/// Complete EFI health diagnostic report shared across SteamOS and Windows.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct DiagnosticsReport {
    pub healthy: bool,
    pub secure_boot_state: SecureBootState,
    pub host_esp: Option<HostEspInfo>,
    pub deckboot_efi_valid: bool,
    pub deckboot_efi_sha256: Option<String>,
    pub expected_efi_sha256: Option<String>,
    pub deckboot_boot_num: Option<u16>,
    pub boot_order: Vec<u16>,
    pub boot_next: Option<u16>,
    pub ephemeral_boot_nums: Vec<u16>,
    pub steamos_boot_num: Option<u16>,
    pub steamos_loader_intact: bool,
    pub loop_guard_state: Option<String>,
    pub handoff: BootHandoffSummary,
    pub findings: Vec<DiagnosticFinding>,
}

impl DiagnosticsReport {
    #[must_use]
    pub fn has_code(&self, code: DiagnosticCode) -> bool {
        self.findings.iter().any(|f| f.code == code)
    }
}

/// Reads UEFI `BootNext` (`u16`) if currently set in NVRAM.
pub(crate) fn read_boot_next(fw: &impl FirmwareBackend) -> Result<Option<u16>, HelperError> {
    match fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootNext")? {
        Some(rec) => decode_boot_next(&rec.data)
            .map(Some)
            .map_err(|_| HelperError::FirmwareIo {
                detail: "invalid BootNext reference".into(),
            }),
        None => Ok(None),
    }
}

/// Returns `true` if `candidate` refers to SteamOS `/efi`, `/boot/efi`, or A/B Slot EFI (`efi-A` / `efi-B`).
pub(crate) fn is_ab_slot_or_forbidden_efi(candidate: &HostEspCandidate) -> bool {
    let normalized_mount = normalize_mount_path(&candidate.mount_path);
    if !normalized_mount.is_empty() && is_forbidden_efi_mount(&normalized_mount) {
        return true;
    }
    if candidate
        .part_label
        .as_deref()
        .is_some_and(is_steamos_ab_slot_label)
    {
        return true;
    }
    if candidate
        .device_path
        .as_deref()
        .is_some_and(is_steamos_ab_slot_device)
    {
        return true;
    }
    false
}

/// Executes read-only EFI Health Diagnostics across firmware NVRAM, Host ESP, A/B Slot EFI
/// boundaries, Boot-Loop Guard `state.bin`, and volatile Boot Handoff Metadata.
pub fn run_efi_diagnostics<P: HelperPlatform>(
    core: &HelperCore<P>,
) -> Result<DiagnosticsReport, HelperError> {
    let fw = core.platform().firmware();
    let esp_backend = core.platform().esp();
    let probe = core.platform().probe();

    let secure_boot_state = read_secure_boot_state(fw)?;
    let boot_order = read_boot_order(fw)?;
    let boot_next = read_boot_next(fw)?;
    let candidates = probe.probe_esp_candidates()?;
    let selected_esp = select_host_esp(&candidates).ok();
    let host_esp = selected_esp.as_ref().map(HostEspInfo::from_candidate);
    let boot_entries = enumerate_boot_entries(fw, selected_esp.as_ref())?;
    let handoff = read_boot_handoff(fw)?;

    let deckboot_entry = boot_entries.iter().find(|e| e.is_deckboot);
    let deckboot_boot_num = deckboot_entry.map(|e| e.boot_num);
    let ephemeral_boot_nums: Vec<u16> = boot_entries
        .iter()
        .filter(|e| e.is_ephemeral)
        .map(|e| e.boot_num)
        .collect();

    let steamos_boot_num = boot_entries
        .iter()
        .find(|e| {
            e.is_native_os
                && selected_esp
                    .as_ref()
                    .is_some_and(|esp| crate::core::on_partition(e.gpt_part_uuid.as_deref(), esp))
                && e.efi_file_path
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(STEAMOS_LOADER_UEFI_PATH))
        })
        .map(|e| e.boot_num);

    let expected_efi_sha256 = core.load_expected_efi_hash()?;

    let mut findings = Vec::new();

    let pending = crate::snapshots::pending_rollback(core, selected_esp.as_ref())?;
    let can_rollback = |host: &crate::HostEspCandidate| {
        core.list_snapshots().is_ok_and(|list| {
            list.snapshots.iter().any(|snap| {
                snap.integrity_ok
                    && crate::core::on_partition(Some(&snap.host_esp_part_uuid), host)
                    && pending.as_deref().is_none_or(|id| id == snap.snapshot_id)
            })
        })
    };
    if let Some(id) = pending.as_deref() {
        let repair_available = selected_esp.as_ref().is_some_and(can_rollback);
        findings.push(DiagnosticFinding {
            code: DiagnosticCode::SnapshotRollbackInterrupted,
            risk: DiagnosticRisk::RequiresConfirmation,
            summary: "Boot Snapshot rollback interrupted".into(),
            detail: if repair_available {
                format!("Retry rollback of {id} with explicit confirmation to finish restoring the files and firmware state.")
            } else {
                format!("No matching verified local snapshot. Retry on the original OS with snapshot {id}.")
            },
            repair_action: repair_available.then(|| "rollback_snapshot".into()),
            repair_available,
        });
    }

    if selected_esp.is_none() {
        findings.push(DiagnosticFinding {
            code: DiagnosticCode::HostEspUnavailable,
            risk: DiagnosticRisk::RequiresConfirmation,
            summary: "Host ESP unavailable".into(),
            detail: select_host_esp(&candidates).unwrap_err(),
            repair_action: None,
            repair_available: false,
        });
    }
    if secure_boot_state == SecureBootState::Unknown {
        findings.push(DiagnosticFinding {
            code: DiagnosticCode::SecureBootUnknown,
            risk: DiagnosticRisk::RequiresConfirmation,
            summary: "Secure Boot state unknown".into(),
            detail: "Check that Secure Boot is disabled before making firmware changes.".into(),
            repair_action: None,
            repair_available: false,
        });
    }

    // --- High-Risk Check 1: Secure Boot enabled ---
    if secure_boot_state == SecureBootState::Enabled {
        findings.push(DiagnosticFinding {
            code: DiagnosticCode::SecureBootEnabled,
            risk: DiagnosticRisk::RequiresConfirmation,
            summary: "UEFI Secure Boot is enabled".to_string(),
            detail: "SecureBoot variable is 1; DeckBoot v1 requires Secure Boot to be disabled in UEFI firmware settings before altering boot entries.".to_string(),
            repair_action: None,
            repair_available: false,
        });
    }

    // --- High-Risk Check 2: Misinstallation on /efi or A/B Slot EFI (efi-A / efi-B) ---
    let mut misinstalled_locations = Vec::new();
    for cand in &candidates {
        if !is_ab_slot_or_forbidden_efi(cand) {
            continue;
        }
        let mut has_assets = false;
        for path in ["EFI/deckboot/deckboot.efi", "EFI/deckboot/deckboot.toml"] {
            match esp_backend.file_exists_on_esp(cand, path) {
                Ok(found) => has_assets |= found,
                Err(err) => findings.push(DiagnosticFinding {
                    code: DiagnosticCode::AbSlotUnreadable,
                    risk: DiagnosticRisk::RequiresConfirmation,
                    summary: "SteamOS A/B slot status unknown".into(),
                    detail: format!("Cannot inspect {}/{path}: {err}", cand.mount_path),
                    repair_action: None,
                    repair_available: false,
                }),
            }
        }
        let entry_points_here = boot_entries.iter().any(|entry| {
            entry
                .efi_file_path
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(crate::DECKBOOT_EFI_UEFI_PATH))
                && crate::core::on_partition(entry.gpt_part_uuid.as_deref(), cand)
        });

        if has_assets || entry_points_here {
            misinstalled_locations.push(format!(
                "{} (label={:?}, uuid={:?})",
                cand.mount_path, cand.part_label, cand.part_uuid
            ));
        }
    }
    if !misinstalled_locations.is_empty() {
        findings.push(DiagnosticFinding {
            code: DiagnosticCode::MisinstalledOnAbSlotEfi,
            risk: DiagnosticRisk::RequiresConfirmation,
            summary: "DeckBoot detected on forbidden /efi or A/B Slot EFI partition".to_string(),
            detail: format!(
                "DeckBoot assets or Firmware Boot Entry reference forbidden SteamOS A/B Slot EFI partition(s): {}. Remove from /efi and install strictly on Host ESP (/esp).",
                misinstalled_locations.join("; ")
            ),
            repair_action: None,
            repair_available: false,
        });
    }

    // --- Inspect Host ESP space, deckboot.efi integrity, steamcl.efi integrity, and state.bin ---
    let mut deckboot_efi_valid = false;
    let mut deckboot_efi_sha256 = None;
    let mut steamos_loader_intact = false;
    let mut loop_guard_state = None;

    if let Some(ref esp) = selected_esp {
        // High-Risk Check 3: Host ESP free space below safety budget
        if esp.free_bytes < MIN_ESP_FREE_BYTES {
            findings.push(DiagnosticFinding {
                code: DiagnosticCode::EspLowSpace,
                risk: DiagnosticRisk::RequiresConfirmation,
                summary: "Host ESP free space below safety budget".to_string(),
                detail: format!(
                    "Host ESP '{}' has {} bytes free (minimum safety budget is {} bytes).",
                    esp.mount_path, esp.free_bytes, MIN_ESP_FREE_BYTES
                ),
                repair_action: None,
                repair_available: false,
            });
        }

        // High-Risk Check 4: deckboot.efi missing, invalid PE32+, or SHA-256 mismatch
        match esp_backend.read_deckboot_file(esp, DECKBOOT_EFI_FILENAME)? {
            None => {
                findings.push(DiagnosticFinding {
                    code: DiagnosticCode::DeckBootEfiMissingOrCorrupt,
                    risk: DiagnosticRisk::RequiresConfirmation,
                    summary: "DeckBoot UEFI binary is missing from Host ESP".to_string(),
                    detail: format!(
                        "{}/EFI/deckboot/{DECKBOOT_EFI_FILENAME} was not found on Host ESP; reinstall or roll back a verified Boot Snapshot.",
                        esp.mount_path.trim_end_matches('/')
                    ),
                    repair_action: None,
                    repair_available: false,
                });
            }
            Some(bytes) => {
                let actual_sha = sha256_hex(&bytes);
                deckboot_efi_sha256 = Some(actual_sha.clone());
                if let Err(pe_err) = validate_uefi_pe32_plus(&bytes) {
                    findings.push(DiagnosticFinding {
                        code: DiagnosticCode::DeckBootEfiMissingOrCorrupt,
                        risk: DiagnosticRisk::RequiresConfirmation,
                        summary: "DeckBoot UEFI binary failed PE32+ integrity validation"
                            .to_string(),
                        detail: format!(
                            "{}/EFI/deckboot/{DECKBOOT_EFI_FILENAME} is corrupted ({pe_err}); silent Boot Guard will NOT overwrite it.",
                            esp.mount_path.trim_end_matches('/')
                        ),
                        repair_action: None,
                        repair_available: false,
                    });
                } else if let Some(ref expected) = expected_efi_sha256
                    && !actual_sha.eq_ignore_ascii_case(expected)
                {
                    findings.push(DiagnosticFinding {
                        code: DiagnosticCode::DeckBootEfiMissingOrCorrupt,
                        risk: DiagnosticRisk::RequiresConfirmation,
                        summary: "DeckBoot UEFI binary SHA-256 mismatch".to_string(),
                        detail: format!(
                            "Expected SHA-256 {expected}, found {actual_sha}; silent Boot Guard refuses to alter NVRAM or overwrite the binary without explicit confirmation."
                        ),
                        repair_action: None,
                        repair_available: false,
                    });
                } else if expected_efi_sha256.is_none() {
                    findings.push(DiagnosticFinding {
                        code: DiagnosticCode::DeckBootEfiMissingOrCorrupt,
                        risk: DiagnosticRisk::RequiresConfirmation,
                        summary: "DeckBoot image cannot be verified".into(),
                        detail: "No valid installation hash was recorded. Reinstall or restore a verified snapshot.".into(),
                        repair_action: Some("rollback_snapshot".into()),
                        repair_available: false,
                    });
                } else {
                    deckboot_efi_valid = true;
                }
            }
        }

        // Inspect SteamOS Stage-1 loader (\EFI\steamos\steamcl.efi) read-only for one-click repair availability
        let loader = esp_backend.read_esp_file_readonly(esp, STEAMOS_LOADER_REL_PATH);
        steamos_loader_intact =
            matches!(&loader,Ok(Some(bytes)) if validate_uefi_pe32_plus(bytes).is_ok());
        if !steamos_loader_intact {
            let (code, detail) = match loader {
                Err(err) => (
                    DiagnosticCode::SteamosLoaderUnreadable,
                    format!("Cannot inspect {STEAMOS_LOADER_REL_PATH}: {err}"),
                ),
                _ => (
                    DiagnosticCode::SteamosLoaderMissingOrCorrupt,
                    format!(
                        "{STEAMOS_LOADER_REL_PATH} is missing or not a valid x86_64 EFI application"
                    ),
                ),
            };
            findings.push(DiagnosticFinding {
                code,
                risk: DiagnosticRisk::RequiresConfirmation,
                summary: "SteamOS loader file could not be verified".into(),
                detail,
                repair_action: None,
                repair_available: false,
            });
        }

        // Inspect Boot-Loop Guard state.bin read-only
        loop_guard_state = match esp_backend.read_deckboot_file(esp, DECKBOOT_STATE_FILENAME)? {
            None => Some("absent".to_string()),
            Some(raw) => match BootLoopState::decode(&raw) {
                Ok(st) => Some(st.status.as_str().to_string()),
                Err(err) => Some(format!("corrupt:{err}")),
            },
        };
    }

    // --- High-Risk Check 5: SteamOS steamcl.efi Firmware Boot Entry missing from NVRAM ---
    if steamos_boot_num.is_none() {
        let detail = if steamos_loader_intact {
            "No active SteamOS Firmware Boot Entry pointing to \\EFI\\steamos\\steamcl.efi was found in NVRAM, but \\EFI\\steamos\\steamcl.efi on Host ESP passed PE32+ validation and is ready for confirmed one-click repair.".to_string()
        } else {
            "No active SteamOS Firmware Boot Entry pointing to \\EFI\\steamos\\steamcl.efi was found in NVRAM, and \\EFI\\steamos\\steamcl.efi is absent or failed PE32+ validation on Host ESP.".to_string()
        };
        findings.push(DiagnosticFinding {
            code: DiagnosticCode::SteamosEntryMissing,
            risk: DiagnosticRisk::RequiresConfirmation,
            summary: "SteamOS Firmware Boot Entry is missing from NVRAM".to_string(),
            detail,
            repair_action: Some(REPAIR_ACTION_STEAMOS_ENTRY.to_string()),
            repair_available: steamos_loader_intact,
        });
    }

    // --- Low-Risk Check 1: DeckBoot Firmware Boot Entry missing while deckboot.efi is intact ---
    if deckboot_boot_num.is_none() && deckboot_efi_valid {
        findings.push(DiagnosticFinding {
            code: DiagnosticCode::DeckBootEntryMissing,
            risk: DiagnosticRisk::AutoHealable,
            summary: "DeckBoot Firmware Boot Entry missing while deckboot.efi is intact".to_string(),
            detail: "No DeckBoot BootXXXX entry exists in NVRAM, while Host ESP /EFI/deckboot/deckboot.efi passed integrity checks; eligible for silent Boot Guard recreation.".to_string(),
            repair_action: None,
            repair_available: true,
        });
    }

    // --- Low-Risk Check 2: BootOrder hijacked while DeckBoot entry exists and binary is intact ---
    if let Some(db_num) = deckboot_boot_num
        && deckboot_efi_valid
        && boot_order.first().copied() != Some(db_num)
    {
        findings.push(DiagnosticFinding {
            code: DiagnosticCode::BootOrderHijacked,
            risk: DiagnosticRisk::AutoHealable,
            summary: "BootOrder priority hijacked from DeckBoot".to_string(),
            detail: format!(
                "DeckBoot (Boot{db_num:04X}) is intact but not first in BootOrder ({boot_order:?}); eligible for silent Boot Guard priority restore."
            ),
            repair_action: None,
            repair_available: true,
        });
    }

    // --- Low-Risk Check 3: Leftover Ephemeral Boot Slot or stale BootNext pointing to one ---
    let boot_next_is_ephemeral = boot_next.is_some_and(|next| ephemeral_boot_nums.contains(&next));
    if !ephemeral_boot_nums.is_empty() || boot_next_is_ephemeral {
        findings.push(DiagnosticFinding {
            code: DiagnosticCode::StaleEphemeralBootSlot,
            risk: DiagnosticRisk::AutoHealable,
            summary: "Leftover Ephemeral Boot Slot detected in NVRAM".to_string(),
            detail: format!(
                "Found stale DeckBoot-Temp slot(s) {ephemeral_boot_nums:?} (BootNext={boot_next:?}); eligible for silent Boot Guard cleanup."
            ),
            repair_action: None,
            repair_available: true,
        });
    }

    if let Some(host) = &selected_esp
        && let Some(damage) = findings
            .iter_mut()
            .find(|f| f.code == DiagnosticCode::DeckBootEfiMissingOrCorrupt)
    {
        damage.repair_action = Some("rollback_snapshot".into());
        damage.repair_available = can_rollback(host);
    }
    let healthy = findings.is_empty();

    Ok(DiagnosticsReport {
        healthy,
        secure_boot_state,
        host_esp,
        deckboot_efi_valid,
        deckboot_efi_sha256,
        expected_efi_sha256,
        deckboot_boot_num,
        boot_order,
        boot_next,
        ephemeral_boot_nums,
        steamos_boot_num,
        steamos_loader_intact,
        loop_guard_state,
        handoff,
        findings,
    })
}
