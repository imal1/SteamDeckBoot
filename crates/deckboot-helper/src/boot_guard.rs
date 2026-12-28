//! Cross-platform Silent Boot Guard Self-Healing Engine (ADR-0001, ADR-0005, ADR-0007).
//!
//! Dispatched by `deckboot-helper boot-guard` on both SteamOS (`deckboot-guard.service`) and
//! Windows (`\DeckBoot\BootGuard`), and via Varlink `io.deckboot.Helper.RunBootGuard`.
//!
//! Strictly enforces the silent self-healing boundary:
//! 1. Atomically confirms pending `state.bin` guarded boots (`PendingConfirm` -> `Confirmed`).
//! 2. Silently heals ONLY the 3 low-risk own-entry items (`BootOrderHijacked`,
//!    `DeckBootEntryMissing` when `deckboot.efi` is valid, `StaleEphemeralBootSlot`).
//! 3. Refuses ALL silent NVRAM alterations whenever Secure Boot is enabled, `deckboot.efi` is
//!    missing/corrupt/tampered, or DeckBoot is misinstalled on `/efi` (`efi-A`/`efi-B`).
//! 4. NEVER creates, modifies, or deletes SteamOS, Windows, or other OS boot entries.

use boot_config::NVRAM_BOOT_LABEL;
use boot_config::boot_option::{
    EFI_GLOBAL_VARIABLE_GUID_STR, EFI_VARIABLE_NV_BS_RT, EfiLoadOption,
    append_file_path_node_bytes, encode_boot_order, format_boot_var_name,
};
use boot_config::state::{BootLoopState, STATE_BIN_SIZE};
use serde::{Deserialize, Serialize};

use crate::audit::{AuditOperation, AuditOutcome};
use crate::core::{
    HelperCore, choose_deckboot_boot_slot, enumerate_boot_entries, read_boot_order,
    select_host_esp, sha256_hex, validate_uefi_pe32_plus,
};
use crate::device_path::build_gpt_hd_device_path;
use crate::diagnostics::{
    DiagnosticCode, DiagnosticsReport, STEAMOS_LOADER_REL_PATH, STEAMOS_LOADER_UEFI_PATH,
    read_boot_next, run_efi_diagnostics,
};
use crate::model::{
    DECKBOOT_EFI_UEFI_PATH, DECKBOOT_STATE_FILENAME, HelperError, HostEspCandidate,
};
use crate::traits::{EspBackend, FirmwareBackend, HelperPlatform, HostProbe, ServiceBackend};

/// Match the ID used by deckboot-efi discovery: GPT partition UUID + canonical UEFI path.
fn local_target<P: HelperPlatform>(esp: &HostEspCandidate) -> Option<String> {
    let uuid = esp
        .part_uuid
        .as_deref()?
        .trim_matches(['{', '}'])
        .to_ascii_lowercase();
    Some(format!(
        "{uuid}:{}",
        P::GUARD_LOADER_PATH?.to_ascii_uppercase()
    ))
}

/// Update only the local guard membership. Keep comments, unknown keys, and the other OS.
pub(crate) fn guard_config<P: HelperPlatform>(
    esp: &HostEspCandidate,
    text: &str,
    enabled: bool,
    live_targets: Option<&[String]>,
) -> Result<String, HelperError> {
    let mut doc = crate::core::validate_config_toml(text)?;
    let Some(target) = local_target::<P>(esp) else {
        return Ok(text.to_string());
    };
    let key = "boot_guard_targets";
    let in_section = doc
        .get("boot_guard")
        .and_then(|section| section.get(key))
        .is_some();
    if in_section && doc.contains_key(key) {
        return Err(HelperError::InvalidConfig {
            detail: "ambiguous boot_guard_targets".into(),
        });
    }
    let table = if in_section {
        doc["boot_guard"]
            .as_table_mut()
            .ok_or_else(|| HelperError::InvalidConfig {
                detail: "invalid [boot_guard] section".into(),
            })?
    } else {
        doc.as_table_mut()
    };
    if !table.contains_key(key) {
        if !enabled
            && !live_targets
                .is_some_and(|list| list.iter().any(|id| !id.eq_ignore_ascii_case(&target)))
        {
            return Ok(text.to_string());
        }
        table[key] = toml_edit::value(toml_edit::Array::new());
    }
    let targets = table[key]
        .as_array_mut()
        .ok_or_else(|| HelperError::InvalidConfig {
            detail: "expected boot_guard_targets array".into(),
        })?;
    let matches = |item: &toml_edit::Value| {
        item.as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(&target))
    };
    // Rollback restores preferences, but other OS installations own their live registrations.
    let mut changed = false;
    if let Some(live) = live_targets {
        let before = targets.len();
        targets.retain(|value| {
            matches(value)
                || value
                    .as_str()
                    .is_some_and(|id| live.iter().any(|other| other.eq_ignore_ascii_case(id)))
        });
        changed = before != targets.len();
        for id in live {
            if !id.eq_ignore_ascii_case(&target)
                && !targets
                    .iter()
                    .any(|v| v.as_str().is_some_and(|old| old.eq_ignore_ascii_case(id)))
            {
                targets.push(id.as_str());
                changed = true;
            }
        }
    }
    if targets.iter().any(matches) != enabled {
        if enabled {
            targets.push(target);
        } else {
            targets.retain(|value| !matches(value));
        }
        changed = true;
    }
    if !changed {
        return Ok(text.to_string());
    }
    let result = doc.to_string();
    crate::core::validate_config_toml(&result)?;
    Ok(result)
}

/// Concrete silent action performed during a Boot Guard run.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
#[cfg_attr(target_os = "linux", zlink(rename_all = "snake_case"))]
#[serde(rename_all = "snake_case")]
pub enum BootGuardAction {
    ConfirmedBootLoopState,
    RestoredBootOrderPriority,
    RecreatedDeckBootEntry,
    CleanedStaleEphemeralSlot,
}

/// Result returned by [`HelperCore::run_boot_guard`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct BootGuardRunReport {
    pub boot_guard_enabled: bool,
    pub executed: bool,
    pub blocked: bool,
    pub state_bin_confirmed: bool,
    pub healed_actions: Vec<BootGuardAction>,
    pub warnings: Vec<String>,
    pub skipped_reasons: Vec<String>,
    pub diagnostics: DiagnosticsReport,
}

/// Runs the shared Boot Guard silent self-healing engine.
pub(crate) fn run_silent_boot_guard<P: HelperPlatform>(
    core: &HelperCore<P>,
    force: bool,
    audit: &mut AuditOperation,
) -> Result<BootGuardRunReport, HelperError> {
    let boot_guard_enabled = core.platform().service().is_boot_guard_enabled()?;
    if !boot_guard_enabled && !force {
        let diagnostics = run_efi_diagnostics(core)?;
        audit.outcome = AuditOutcome::NoOp;
        audit.details = "Boot Guard is disabled".into();
        return Ok(BootGuardRunReport {
            boot_guard_enabled: false,
            executed: false,
            blocked: false,
            state_bin_confirmed: false,
            healed_actions: Vec::new(),
            warnings: Vec::new(),
            skipped_reasons: vec!["Boot Guard is disabled".to_string()],
            diagnostics,
        });
    }

    let mut healed_actions = Vec::new();
    let mut warnings = Vec::new();
    let mut skipped_reasons = Vec::new();
    let mut state_bin_confirmed = false;

    // Check all safety conditions before touching ESP or firmware.
    let initial_diag = run_efi_diagnostics(core)?;

    let mut hard_blockers = Vec::new();
    for code in [
        DiagnosticCode::SecureBootUnknown,
        DiagnosticCode::HostEspUnavailable,
        DiagnosticCode::EspLowSpace,
        DiagnosticCode::AbSlotUnreadable,
    ] {
        if initial_diag.has_code(code) {
            hard_blockers.push(format!("{code:?}: refusing silent modifications"));
        }
    }
    if initial_diag.has_code(DiagnosticCode::SnapshotRollbackInterrupted) {
        hard_blockers
            .push("Interrupted snapshot rollback requires explicit confirmation".to_string());
    }
    if initial_diag.has_code(DiagnosticCode::SecureBootEnabled) {
        hard_blockers.push(
            "Secure Boot is enabled; refusing silent NVRAM modifications (ADR-0002/ADR-0007)"
                .to_string(),
        );
    }
    if initial_diag.has_code(DiagnosticCode::DeckBootEfiMissingOrCorrupt) {
        hard_blockers.push(
            "deckboot.efi is missing, corrupt, or mismatched; refusing silent NVRAM alteration or binary overwrite"
                .to_string(),
        );
    }
    if initial_diag.has_code(DiagnosticCode::MisinstalledOnAbSlotEfi) {
        hard_blockers.push(
            "DeckBoot detected on forbidden /efi or A/B Slot EFI; refusing silent NVRAM modifications"
                .to_string(),
        );
    }

    if !hard_blockers.is_empty() {
        skipped_reasons.extend(hard_blockers.clone());
        let post_diag = initial_diag;
        audit.outcome = AuditOutcome::Blocked;
        audit.details = hard_blockers.join("; ");
        return Ok(BootGuardRunReport {
            boot_guard_enabled,
            executed: true,
            blocked: true,
            state_bin_confirmed,
            healed_actions,
            warnings,
            skipped_reasons,
            diagnostics: post_diag,
        });
    }

    // Inspect and confirm `<host_esp>/EFI/deckboot/state.bin` if pending guarded confirm.
    let candidates = core.platform().probe().probe_esp_candidates()?;
    let selected_esp = select_host_esp(&candidates).ok();
    if selected_esp
        .as_ref()
        .and_then(|esp| esp.part_uuid.as_deref())
        != initial_diag
            .host_esp
            .as_ref()
            .map(|esp| esp.part_uuid.as_str())
    {
        return Err(HelperError::HostEspInvalid {
            detail: "Host ESP changed during diagnostics".into(),
        });
    }
    if boot_guard_enabled && let Some(ref esp) = selected_esp {
        match confirm_pending_state_bin(core, esp, audit) {
            Ok(Some(change_desc)) => {
                state_bin_confirmed = true;
                healed_actions.push(BootGuardAction::ConfirmedBootLoopState);
                audit.record(change_desc)?;
            }
            Ok(None) => {}
            Err(warn_msg) => {
                warnings.push(warn_msg);
            }
        }
    }

    // Safe silent healing of ONLY the 3 low-risk own-entry items!
    let fw = core.platform().firmware();
    let ephemeral_nums = initial_diag.ephemeral_boot_nums.clone();

    // 3a. Clean leftover Ephemeral Boot Slot(s) and stale BootNext pointing to an ephemeral slot.
    if initial_diag.has_code(DiagnosticCode::StaleEphemeralBootSlot) {
        let current_boot_next = read_boot_next(fw)?;
        if let Some(next_num) = current_boot_next
            && ephemeral_nums.contains(&next_num)
        {
            audit.intent("nvram:delete:BootNext")?;
            fw.delete_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootNext")?;
            audit.record(format!("nvram:delete:BootNext(0x{next_num:04X})"))?;
        }
        // Strip any ephemeral slots from BootOrder if they somehow appeared there.
        let cur_order = read_boot_order(fw)?;
        if cur_order.iter().any(|n| ephemeral_nums.contains(n)) {
            let filtered: Vec<u16> = cur_order
                .into_iter()
                .filter(|n| !ephemeral_nums.contains(n))
                .collect();
            audit.intent("nvram:write:BootOrder")?;
            fw.write_var(
                EFI_GLOBAL_VARIABLE_GUID_STR,
                "BootOrder",
                EFI_VARIABLE_NV_BS_RT,
                &encode_boot_order(&filtered),
            )?;
            audit.record(format!("nvram:write:BootOrder={filtered:?}"))?;
        }
        if read_boot_next(fw)?.is_some_and(|n| ephemeral_nums.contains(&n))
            || read_boot_order(fw)?
                .iter()
                .any(|n| ephemeral_nums.contains(n))
        {
            return Err(HelperError::FirmwareIo {
                detail: "temporary slot remains referenced".into(),
            });
        }
        for &num in &ephemeral_nums {
            let name = format_boot_var_name(num);
            if !fw
                .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &name)?
                .is_some_and(|rec| {
                    EfiLoadOption::decode(&rec.data).is_ok_and(|option| option.is_ephemeral())
                })
            {
                return Err(HelperError::FirmwareIo {
                    detail: format!("ownership of {name} changed"),
                });
            }
            audit.intent(format!("nvram:delete:{name}"))?;
            fw.delete_var(EFI_GLOBAL_VARIABLE_GUID_STR, &name)?;
            audit.record(format!("nvram:delete:{name}"))?;
        }
        healed_actions.push(BootGuardAction::CleanedStaleEphemeralSlot);
    }

    // 3b. Recreate missing DeckBoot Firmware Boot Entry ONLY when Host ESP deckboot.efi is intact.
    if initial_diag.has_code(DiagnosticCode::DeckBootEntryMissing)
        && initial_diag.deckboot_efi_valid
        && let Some(ref esp) = selected_esp
    {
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
        let file_path_list =
            append_file_path_node_bytes(&hd_dp, DECKBOOT_EFI_UEFI_PATH).map_err(|e| {
                HelperError::FirmwareIo {
                    detail: format!("failed to build DeckBoot DevicePath: {e:?}"),
                }
            })?;
        let load_opt = EfiLoadOption::new_active(NVRAM_BOOT_LABEL, file_path_list, Vec::new());
        let encoded_opt = load_opt.encode().map_err(|e| HelperError::FirmwareIo {
            detail: format!("failed to encode DeckBoot EFI_LOAD_OPTION: {e:?}"),
        })?;

        let existing_nums = fw.list_boot_vars()?;
        let new_boot_num = choose_deckboot_boot_slot(fw, &existing_nums)?;
        let var_name = format_boot_var_name(new_boot_num);
        audit.intent(format!("nvram:write:{var_name}"))?;
        fw.write_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            &var_name,
            EFI_VARIABLE_NV_BS_RT,
            &encoded_opt,
        )?;
        audit.record(format!("nvram:write:{var_name}"))?;

        let cur_order = read_boot_order(fw)?;
        let mut new_order = Vec::with_capacity(cur_order.len() + 1);
        new_order.push(new_boot_num);
        for num in cur_order {
            if num != new_boot_num && !ephemeral_nums.contains(&num) && !new_order.contains(&num) {
                new_order.push(num);
            }
        }
        audit.intent("nvram:write:BootOrder")?;
        fw.write_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "BootOrder",
            EFI_VARIABLE_NV_BS_RT,
            &encode_boot_order(&new_order),
        )?;
        audit.record(format!("nvram:write:BootOrder={new_order:?}"))?;
        healed_actions.push(BootGuardAction::RecreatedDeckBootEntry);
    } else if initial_diag.has_code(DiagnosticCode::BootOrderHijacked)
        && initial_diag.deckboot_efi_valid
        && let Some(db_num) = initial_diag.deckboot_boot_num
    {
        // 3c. Restore DeckBoot to first position in BootOrder without touching any other OS entry.
        let cur_order = read_boot_order(fw)?;
        let mut new_order = Vec::with_capacity(cur_order.len() + 1);
        new_order.push(db_num);
        for num in cur_order {
            if num != db_num && !ephemeral_nums.contains(&num) && !new_order.contains(&num) {
                new_order.push(num);
            }
        }
        audit.intent("nvram:write:BootOrder")?;
        fw.write_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "BootOrder",
            EFI_VARIABLE_NV_BS_RT,
            &encode_boot_order(&new_order),
        )?;
        audit.record(format!("nvram:write:BootOrder={new_order:?}"))?;
        healed_actions.push(BootGuardAction::RestoredBootOrderPriority);
    }

    // Record remaining high-risk findings (such as SteamosEntryMissing or EspLowSpace) as untouched.
    let post_diag = run_efi_diagnostics(core)?;
    for finding in &post_diag.findings {
        if matches!(
            finding.risk,
            crate::diagnostics::DiagnosticRisk::RequiresConfirmation
        ) {
            skipped_reasons.push(format!(
                "high-risk finding {:?} left untouched (requires explicit user confirmation)",
                finding.code
            ));
        }
    }

    let outcome = if healed_actions.is_empty() {
        AuditOutcome::NoOp
    } else {
        AuditOutcome::Success
    };
    let details = if healed_actions.is_empty() {
        if warnings.is_empty() {
            "Boot Guard verified DeckBoot entry; no silent heal needed".to_string()
        } else {
            format!(
                "Boot Guard completed with warnings: {}",
                warnings.join("; ")
            )
        }
    } else {
        format!("Boot Guard silently applied actions: {healed_actions:?}")
    };
    audit.outcome = outcome;
    audit.details = details;

    Ok(BootGuardRunReport {
        boot_guard_enabled,
        executed: true,
        blocked: false,
        state_bin_confirmed,
        healed_actions,
        warnings,
        skipped_reasons,
        diagnostics: post_diag,
    })
}

/// Result returned by [`HelperCore::repair_steamos_entry`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct RepairSteamOsReport {
    pub steamos_boot_num: u16,
    pub created_new_entry: bool,
    pub steamcl_sha256: String,
    pub boot_order: Vec<u16>,
}

/// Confirmed one-click repair restoring the SteamOS `steamcl.efi` Firmware Boot Entry in NVRAM
/// without overwriting any `.efi` binary on Host ESP (ADR-0001, ADR-0007).
pub(crate) fn repair_steamos_boot_entry<P: HelperPlatform>(
    core: &HelperCore<P>,
    confirmed: bool,
    audit: &mut AuditOperation,
) -> Result<RepairSteamOsReport, HelperError> {
    if !confirmed {
        return Err(HelperError::ConfirmationRequired {
            detail: "repairing SteamOS Firmware Boot Entry is a high-risk operation and requires explicit user confirmation (confirmed=true)".to_string(),
        });
    }

    let candidates = core.platform().probe().probe_esp_candidates()?;
    let esp =
        select_host_esp(&candidates).map_err(|detail| HelperError::HostEspInvalid { detail })?;
    crate::snapshots::require_committed(core, &esp)?;

    // Read-only verification of \EFI\steamos\steamcl.efi (strictly zero overwrite!).
    let steamcl_bytes = match core
        .platform()
        .esp()
        .read_esp_file_readonly(&esp, STEAMOS_LOADER_REL_PATH)?
    {
        Some(bytes) => bytes,
        None => {
            return Err(HelperError::SteamosLoaderInvalid {
                detail: format!(
                    "{}/{STEAMOS_LOADER_REL_PATH} was not found on Host ESP",
                    esp.mount_path.trim_end_matches('/')
                ),
            });
        }
    };

    if let Err(pe_err) = validate_uefi_pe32_plus(&steamcl_bytes) {
        return Err(HelperError::SteamosLoaderInvalid {
            detail: format!("Host ESP {STEAMOS_LOADER_REL_PATH} failed PE32+ validation: {pe_err}"),
        });
    }
    let steamcl_sha256 = sha256_hex(&steamcl_bytes);

    let fw = core.platform().firmware();
    let entries = enumerate_boot_entries(fw, Some(&esp))?;
    let deckboot_boot_num = entries.iter().find(|e| e.is_deckboot).map(|e| e.boot_num);
    let is_steamos = |e: &crate::model::FirmwareBootEntryInfo| {
        e.is_native_os
            && e.efi_file_path
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(STEAMOS_LOADER_UEFI_PATH))
    };
    let existing_steamos = entries.iter().find(|entry| is_steamos(entry));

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
    let file_path_list =
        append_file_path_node_bytes(&hd_dp, STEAMOS_LOADER_UEFI_PATH).map_err(|e| {
            HelperError::FirmwareIo {
                detail: format!("failed to build SteamOS DevicePath: {e:?}"),
            }
        })?;
    let load_opt = EfiLoadOption::new_active("SteamOS", file_path_list, Vec::new());
    let encoded_opt = load_opt.encode().map_err(|e| HelperError::FirmwareIo {
        detail: format!("failed to encode SteamOS EFI_LOAD_OPTION: {e:?}"),
    })?;

    let (steamos_boot_num, created_new_entry) = match existing_steamos {
        Some(existing) => (existing.boot_num, false),
        None => {
            let existing_nums = fw.list_boot_vars()?;
            let new_num = choose_deckboot_boot_slot(fw, &existing_nums)?;
            let var_name = format_boot_var_name(new_num);
            audit.intent(format!("nvram:write:{var_name}"))?;
            fw.write_var(
                EFI_GLOBAL_VARIABLE_GUID_STR,
                &var_name,
                EFI_VARIABLE_NV_BS_RT,
                &encoded_opt,
            )?;
            audit.record(format!("nvram:write:{var_name}(SteamOS)"))?;
            (new_num, true)
        }
    };

    // Safely insert SteamOS into BootOrder without demoting DeckBoot if DeckBoot is first.
    let mut new_order = read_boot_order(fw)?;
    if !new_order.contains(&steamos_boot_num) {
        if let Some(db_num) = deckboot_boot_num
            && new_order.first().copied() == Some(db_num)
        {
            new_order.insert(1, steamos_boot_num);
        } else {
            new_order.insert(0, steamos_boot_num);
        }
        audit.intent("nvram:write:BootOrder")?;
        fw.write_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "BootOrder",
            EFI_VARIABLE_NV_BS_RT,
            &encode_boot_order(&new_order),
        )?;
        audit.record(format!("nvram:write:BootOrder={new_order:?}"))?;
    }

    if read_boot_order(fw)? != new_order
        || !enumerate_boot_entries(fw, Some(&esp))?
            .iter()
            .any(|entry| entry.boot_num == steamos_boot_num && is_steamos(entry))
    {
        return Err(HelperError::FirmwareIo {
            detail: format!(
                "SteamOS Boot{steamos_boot_num:04X} or BootOrder failed read-back verification"
            ),
        });
    }

    audit.details =
        format!("SteamOS Boot{steamos_boot_num:04X}, steamcl.efi SHA-256 {steamcl_sha256}");
    Ok(RepairSteamOsReport {
        steamos_boot_num,
        created_new_entry,
        steamcl_sha256,
        boot_order: new_order,
    })
}

/// Checks `<host_esp>/EFI/deckboot/state.bin` and atomically writes `Confirmed` when armed.
///
/// Returns:
/// - `Ok(Some(change_desc))` if `state.bin` was pending guarded confirm and atomically confirmed
/// - `Ok(None)` if `state.bin` is absent or does not need OS confirmation
/// - `Err(warning)` if `state.bin` was corrupt or failed I/O (non-fatal to Boot Guard diagnostics)
fn confirm_pending_state_bin<P: HelperPlatform>(
    core: &HelperCore<P>,
    esp: &HostEspCandidate,
    audit: &mut AuditOperation,
) -> Result<Option<String>, String> {
    let raw_opt = core
        .platform()
        .esp()
        .read_deckboot_file(esp, DECKBOOT_STATE_FILENAME)
        .map_err(|e| format!("failed to read state.bin: {e}"))?;
    let Some(raw) = raw_opt else {
        return Ok(None);
    };

    let state = BootLoopState::decode(&raw)
        .map_err(|e| format!("state.bin failed integrity validation ({e}); left unmodified"))?;
    if !state.needs_os_confirm() || !state.is_auto_countdown() {
        return Ok(None);
    }

    let Some(target) = local_target::<P>(esp) else {
        return Ok(None);
    };
    if !state.matches_target_id(&target) {
        return Ok(None);
    }
    let Some(bytes) = core
        .platform()
        .esp()
        .read_deckboot_file(esp, crate::DECKBOOT_CONFIG_FILENAME)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let config = boot_config::BootConfig::from_toml_bytes(&bytes).map_err(|e| e.to_string())?;
    if !config.is_boot_guard_target(&target) {
        return Ok(None);
    }

    let fw = core.platform().firmware();
    let handoff = crate::core::read_boot_handoff(fw).map_err(|e| e.to_string())?;
    if handoff
        .target_id
        .as_deref()
        .is_some_and(|id| !id.eq_ignore_ascii_case(&target))
        || handoff.target_part_uuid.as_deref().is_some_and(|uuid| {
            !esp.part_uuid
                .as_deref()
                .is_some_and(|part| uuid.eq_ignore_ascii_case(part))
        })
    {
        return Ok(None);
    }
    // A native bypass after a failed chainload must not confirm the failed attempt.
    if state.flags & boot_config::FLAG_BOOTNEXT_PATH == 0
        && (handoff.source.as_deref() != Some("chainload")
            || !handoff
                .target_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(&target)))
    {
        return Ok(None);
    }
    // BootNext resets volatile handoff variables. Check BootCurrent against the actual loader.
    if state.flags & boot_config::FLAG_BOOTNEXT_PATH != 0 {
        if handoff
            .source
            .as_deref()
            .is_some_and(|source| source != "bootnext")
        {
            return Ok(None);
        }
        let current = fw
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootCurrent")
            .map_err(|e| e.to_string())?
            .and_then(|r| boot_config::boot_option::decode_boot_next(&r.data).ok());
        let Some(num) = current.filter(|num| !(0x2000..=0x2fff).contains(num)) else {
            return Ok(None);
        };
        let matches = fw
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &format_boot_var_name(num))
            .map_err(|e| e.to_string())?
            .and_then(|record| EfiLoadOption::decode(&record.data).ok())
            .is_some_and(|opt| {
                let (uuid, path) = boot_config::boot_option::extract_load_option_gpt_uuid_and_path(
                    &opt.file_path_list,
                );
                opt.is_active_boot()
                    && crate::core::hd_matches_host(&opt.file_path_list, esp)
                    && crate::core::on_partition(
                        uuid.map(|guid| crate::device_path::format_uefi_guid(&guid))
                            .as_deref(),
                        esp,
                    )
                    && path
                        .as_deref()
                        .zip(P::GUARD_LOADER_PATH)
                        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
            });
        if !matches {
            return Ok(None);
        }
    }

    let confirmed = state.confirm_os_boot();
    let encoded = confirmed.encode();
    if encoded.len() != STATE_BIN_SIZE {
        return Err(format!(
            "internal state.bin encoding size mismatch ({} != {STATE_BIN_SIZE})",
            encoded.len()
        ));
    }
    BootLoopState::decode(&encoded)
        .map_err(|e| format!("encoded state.bin failed CRC self-check: {e}"))?;

    let expected_sha = sha256_hex(&encoded);
    let written_path = audit
        .write_esp(
            core.platform().esp(),
            esp,
            DECKBOOT_STATE_FILENAME,
            &encoded,
            &expected_sha,
        )
        .map_err(|e| format!("failed to atomically confirm state.bin: {e}"))?;

    Ok(Some(format!(
        "esp:write:{written_path}:status=confirmed:seq={}",
        confirmed.boot_sequence
    )))
}
