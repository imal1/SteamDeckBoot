use boot_config::boot_option::{
    EFI_GLOBAL_VARIABLE_GUID_STR, EFI_VARIABLE_NV_BS_RT, EfiLoadOption,
    append_file_path_node_bytes, decode_boot_next, decode_boot_order, encode_boot_order,
    extract_load_option_gpt_uuid_and_path, format_boot_var_name,
};
use boot_config::handoff::{
    DECKBOOT_HANDOFF_VENDOR_GUID_STR, DECKBOOT_VAR_DEVICE_PART_UUID, DECKBOOT_VAR_SOURCE,
    DECKBOOT_VAR_TARGET_ID, DECKBOOT_VAR_TARGET_PART_UUID, DECKBOOT_VAR_TIME_EXEC_USEC,
    DECKBOOT_VAR_TIME_INIT_USEC, DECKBOOT_VAR_VERSION, UAPI_LOADER_VENDOR_GUID_STR,
    UAPI_VAR_LOADER_DEVICE_PART_UUID, UAPI_VAR_LOADER_INFO, UAPI_VAR_LOADER_TIME_EXEC_USEC,
    UAPI_VAR_LOADER_TIME_INIT_USEC, decode_handoff_string, decode_handoff_u64_decimal,
};
use boot_config::{NVRAM_BOOT_LABEL, VERSION};
use sha2::{Digest, Sha256};

use crate::audit::{
    AuditLogReport, clear_expected_efi_sha256, load_expected_efi_sha256, read_audit_records,
    save_expected_efi_sha256,
};
use crate::boot_guard::{
    BootGuardRunReport, RepairSteamOsReport, guard_config, repair_steamos_boot_entry,
    run_silent_boot_guard,
};
use crate::device_path::{build_gpt_hd_device_path, format_uefi_guid, parse_uefi_guid};
use crate::diagnostics::{DiagnosticsReport, run_efi_diagnostics};
use crate::model::{
    BootGuardReport, BootHandoffSummary, DECKBOOT_CONFIG_FILENAME, DECKBOOT_EFI_FILENAME,
    DECKBOOT_EFI_UEFI_PATH, FirmwareBootEntryInfo, GPT_ESP_TYPE_GUID, HelperError, HelperStatus,
    HostEspCandidate, HostEspInfo, InstallReport, InstallRequest, MAX_CONFIG_BYTES, MAX_EFI_BYTES,
    MIN_ESP_FREE_BYTES, PreflightReport, SecureBootState, UninstallReport, UninstallRequest,
    WriteConfigReport,
};
use crate::snapshots::{
    RollbackSnapshotReport, SnapshotListReport, SnapshotSummary, create_boot_snapshot,
    list_boot_snapshots, rollback_boot_snapshot,
};
use crate::traits::{
    EspBackend, FirmwareBackend, HelperDispatch, HelperPlatform, HostProbe, ServiceBackend,
};

/// Cross-platform Privileged Helper domain engine shared by SteamOS (`#9`), Windows (`#10`),
/// and Boot Guard / Diagnostics / Snapshots (`#11`).
pub struct HelperCore<P: HelperPlatform> {
    platform: P,
}

impl<P: HelperPlatform> HelperCore<P> {
    #[must_use]
    pub fn new(platform: P) -> Self {
        Self { platform }
    }

    /// Exposes the underlying platform adapter for downstream `#11` diagnostics/snapshots.
    #[must_use]
    pub fn platform(&self) -> &P {
        &self.platform
    }

    pub(crate) fn save_expected_efi_hash(&self, sha256: &str) -> Result<(), HelperError> {
        if let Some(state_dir) = self.platform.service().state_dir() {
            save_expected_efi_sha256(&state_dir, sha256)?;
        }
        Ok(())
    }

    pub(crate) fn load_expected_efi_hash(&self) -> Result<Option<String>, HelperError> {
        match self.platform.service().state_dir() {
            Some(state_dir) => load_expected_efi_sha256(&state_dir),
            None => Ok(None),
        }
    }

    pub(crate) fn clear_expected_efi_hash(&self) -> Result<(), HelperError> {
        if let Some(state_dir) = self.platform.service().state_dir() {
            clear_expected_efi_sha256(&state_dir)?;
        }
        Ok(())
    }

    /// Reads structured JSONL audit records from `<state_dir>/audit.jsonl`.
    pub fn read_audit_log(&self, limit: Option<u32>) -> Result<AuditLogReport, HelperError> {
        match self.platform.service().audit_dir() {
            Some(state_dir) => read_audit_records(&state_dir, limit),
            None => Ok(AuditLogReport {
                records: Vec::new(),
                total_valid_records: 0,
                skipped_corrupt_lines: 0,
            }),
        }
    }

    /// Executes read-only EFI Health Diagnostics classifying low-risk auto-healable vs
    /// high-risk confirmation-required items and reading volatile Boot Handoff Metadata.
    pub fn run_diagnostics(&self) -> Result<DiagnosticsReport, HelperError> {
        run_efi_diagnostics(self)
    }

    /// Runs the shared Silent Boot Guard Self-Healing Engine (ADR-0001, ADR-0007).
    pub fn run_boot_guard(&self, force: bool) -> Result<BootGuardRunReport, HelperError> {
        self.audited("boot_guard", |audit| {
            run_silent_boot_guard(self, force, audit)
        })
    }

    /// Confirmed one-click repair restoring the SteamOS `steamcl.efi` Firmware Boot Entry.
    pub fn repair_steamos_entry(
        &self,
        confirmed: bool,
    ) -> Result<RepairSteamOsReport, HelperError> {
        self.audited("repair_steamos_entry", |audit| {
            repair_steamos_boot_entry(self, confirmed, audit)
        })
    }

    /// Creates a lightweight Boot Snapshot (NVRAM + `deckboot.toml` + `prev.efi` + SHA-256 manifest).
    pub fn create_snapshot(&self, reason: Option<String>) -> Result<SnapshotSummary, HelperError> {
        self.audited("create_snapshot", |audit| {
            create_boot_snapshot(self, reason, audit)
        })
    }

    /// Lists all committed Boot Snapshots, ignoring incomplete `.tmp-*` staging directories.
    pub fn list_snapshots(&self) -> Result<SnapshotListReport, HelperError> {
        list_boot_snapshots(self)
    }

    /// Atomically rolls back `prev.efi`, `deckboot.toml`, and `DeckBoot` NVRAM from a verified snapshot.
    pub fn rollback_snapshot(
        &self,
        snapshot_id: &str,
        confirmed: bool,
    ) -> Result<RollbackSnapshotReport, HelperError> {
        self.audited("rollback_snapshot", |audit| {
            rollback_boot_snapshot(self, snapshot_id, confirmed, audit)
        })
    }

    /// Runs strict preflight checks:
    /// - Secure Boot must be explicitly disabled (`SecureBoot == 0`)
    /// - A genuine Host ESP must be located (strictly rejecting `/efi`, `/boot/efi`, and `efi-A`/`efi-B`)
    /// - Host ESP must be writable and have at least [`MIN_ESP_FREE_BYTES`] free
    /// - Existing native OS Firmware Boot Entries are enumerated
    pub fn preflight(&self) -> Result<PreflightReport, HelperError> {
        let secure_boot_state = read_secure_boot_state(self.platform.firmware())?;
        let mut blockers = Vec::new();
        let mut warnings = Vec::new();

        match secure_boot_state {
            SecureBootState::Disabled => {}
            SecureBootState::Enabled => {
                blockers.push(
                    "Secure Boot is enabled (SecureBoot != 0); DeckBoot v1 requires Secure Boot to be disabled".to_string(),
                );
            }
            SecureBootState::Unknown => {
                blockers.push(
                    "Secure Boot state is unreadable/unknown; refusing to proceed without confirming SecureBoot == 0".to_string(),
                );
            }
        }

        let candidates = self.platform.probe().probe_esp_candidates()?;
        let selected_esp = select_host_esp(&candidates);
        let host_esp = match &selected_esp {
            Ok(cand) => {
                if let Err(err) = crate::snapshots::require_committed(self, cand) {
                    blockers.push(err.to_string());
                }
                if cand.free_bytes < MIN_ESP_FREE_BYTES {
                    blockers.push(format!(
                        "Host ESP ({}) has insufficient free space: {} bytes free, require at least {} bytes",
                        cand.mount_path, cand.free_bytes, MIN_ESP_FREE_BYTES
                    ));
                }
                Some(HostEspInfo::from_candidate(cand))
            }
            Err(reason) => {
                blockers.push(format!("Host ESP validation failed: {reason}"));
                None
            }
        };

        let entries = enumerate_boot_entries(self.platform.firmware(), selected_esp.as_ref().ok())?;
        let existing_deckboot_entry = entries.iter().find(|e| e.is_deckboot).map(|e| e.boot_num);
        let native_boot_entries: Vec<FirmwareBootEntryInfo> =
            entries.into_iter().filter(|e| e.is_native_os).collect();

        if native_boot_entries.is_empty() {
            warnings.push(
                "no existing native OS Firmware Boot Entry detected in NVRAM; uninstall will refuse to remove DeckBoot unless a native OS entry exists".to_string(),
            );
        }

        Ok(PreflightReport {
            ok: blockers.is_empty(),
            secure_boot_state,
            host_esp,
            native_boot_entries,
            existing_deckboot_entry,
            blockers,
            warnings,
        })
    }

    /// Reports current helper version, Secure Boot state, Host ESP, installation state,
    /// Boot Guard status, `BootOrder`, Firmware Boot Entries, and volatile Boot Handoff Metadata.
    pub fn status(&self) -> Result<HelperStatus, HelperError> {
        let secure_boot_state = read_secure_boot_state(self.platform.firmware())?;
        let candidates = self.platform.probe().probe_esp_candidates()?;
        let selected_esp = select_host_esp(&candidates).ok();

        let (deckboot_efi_present, deckboot_efi_sha256) = if let Some(ref esp) = selected_esp {
            match self
                .platform
                .esp()
                .read_deckboot_file(esp, DECKBOOT_EFI_FILENAME)?
            {
                Some(bytes) => (true, Some(sha256_hex(&bytes))),
                None => (false, None),
            }
        } else {
            (false, None)
        };

        let boot_order = read_boot_order(self.platform.firmware())?;
        let boot_entries = enumerate_boot_entries(self.platform.firmware(), selected_esp.as_ref())?;
        let deckboot_boot_num = boot_entries
            .iter()
            .find(|e| e.is_deckboot)
            .map(|e| e.boot_num);
        let deckboot_is_first_in_boot_order =
            deckboot_boot_num.is_some_and(|num| boot_order.first().copied() == Some(num));
        let boot_guard_enabled = self.platform.service().is_boot_guard_enabled()?;
        let handoff = read_boot_handoff(self.platform.firmware())?;

        let installed = deckboot_efi_present && deckboot_boot_num.is_some();

        Ok(HelperStatus {
            helper_version: VERSION.to_string(),
            secure_boot_state,
            host_esp_path: selected_esp.as_ref().map(|e| e.mount_path.clone()),
            host_esp_part_uuid: selected_esp.and_then(|e| e.part_uuid),
            installed,
            deckboot_efi_present,
            deckboot_efi_sha256,
            deckboot_boot_num,
            deckboot_is_first_in_boot_order,
            boot_guard_enabled,
            boot_order,
            boot_entries,
            handoff,
        })
    }

    /// Executes zero-overwrite installation:
    /// 1. Enforces preflight (Secure Boot disabled + genuine Host ESP + free space)
    /// 2. Validates the source `deckboot.efi` PE32+ UEFI Application header & optional initial TOML
    /// 3. Atomically writes ONLY `<host_esp>/EFI/deckboot/deckboot.efi` (and optional `deckboot.toml`)
    /// 4. Creates/updates `DeckBoot` `BootXXXX` Firmware Boot Entry and places it first in `BootOrder`
    ///    while preserving all native OS & Insyde firmware entries
    /// 5. Deploys `/opt/deckboot/` and OS service/guard units
    pub fn install(&self, request: InstallRequest) -> Result<InstallReport, HelperError> {
        self.audited("install", |audit| {
            match read_secure_boot_state(self.platform.firmware())? {
                SecureBootState::Disabled => {}
                SecureBootState::Enabled => {
                    return Err(HelperError::SecureBootEnabled {
                        detail: "DeckBoot v1 cannot be installed while UEFI Secure Boot is enabled"
                            .to_string(),
                    });
                }
                SecureBootState::Unknown => {
                    return Err(HelperError::SecureBootUnknown {
                        detail: "cannot confirm SecureBoot == 0; aborting install".to_string(),
                    });
                }
            }

            let candidates = self.platform.probe().probe_esp_candidates()?;
            let esp = select_host_esp(&candidates)
                .map_err(|detail| HelperError::HostEspInvalid { detail })?;
            crate::snapshots::require_committed(self, &esp)?;
            if esp.free_bytes < MIN_ESP_FREE_BYTES {
                return Err(HelperError::EspInsufficientSpace {
                    available_bytes: esp.free_bytes,
                    required_bytes: MIN_ESP_FREE_BYTES,
                });
            }

            let efi_bytes = self
                .platform
                .probe()
                .read_source_efi(&request.efi_source_path)?;
            validate_uefi_pe32_plus(&efi_bytes)?;

            let existing_config = self
                .platform
                .esp()
                .read_deckboot_file(&esp, DECKBOOT_CONFIG_FILENAME)?;
            let config = match (request.initial_config_toml, existing_config.as_ref()) {
                (Some(text), _) => text,
                (None, Some(raw)) => std::str::from_utf8(raw)
                    .map_err(|e| HelperError::InvalidConfig {
                        detail: e.to_string(),
                    })?
                    .to_owned(),
                (None, None) => boot_config::BootConfig::default().to_toml(),
            };
            let config = guard_config::<P>(&esp, &config, request.enable_boot_guard, None)?;
            let write_config = existing_config.as_deref() != Some(config.as_bytes());

            let efi_sha256 = sha256_hex(&efi_bytes);
            let installed_efi_path = audit.write_esp(
                self.platform.esp(),
                &esp,
                DECKBOOT_EFI_FILENAME,
                &efi_bytes,
                &efi_sha256,
            )?;

            if write_config {
                let cfg_bytes = config.as_bytes();
                let cfg_sha = sha256_hex(cfg_bytes);
                audit.write_esp(
                    self.platform.esp(),
                    &esp,
                    DECKBOOT_CONFIG_FILENAME,
                    cfg_bytes,
                    &cfg_sha,
                )?;
            }

            let part_uuid =
                esp.part_uuid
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
            let file_path_list = append_file_path_node_bytes(&hd_dp, DECKBOOT_EFI_UEFI_PATH)
                .map_err(|e| HelperError::FirmwareIo {
                    detail: format!("failed to build UEFI DevicePath: {e:?}"),
                })?;
            let load_opt = EfiLoadOption::new_active(NVRAM_BOOT_LABEL, file_path_list, Vec::new());
            let encoded_opt = load_opt.encode().map_err(|e| HelperError::FirmwareIo {
                detail: format!("failed to encode EFI_LOAD_OPTION: {e:?}"),
            })?;

            let existing_entries = enumerate_boot_entries(self.platform.firmware(), Some(&esp))?;
            let existing_nums = self.platform.firmware().list_boot_vars()?;
            let deckboot_boot_num = match existing_entries.iter().find(|e| e.is_deckboot) {
                Some(entry) => entry.boot_num,
                None => choose_deckboot_boot_slot(self.platform.firmware(), &existing_nums)?,
            };

            let boot_var_name = format_boot_var_name(deckboot_boot_num);
            audit.intent(format!("nvram:write:{boot_var_name}"))?;
            self.platform.firmware().write_var(
                EFI_GLOBAL_VARIABLE_GUID_STR,
                &boot_var_name,
                EFI_VARIABLE_NV_BS_RT,
                &encoded_opt,
            )?;
            audit.record(format!("nvram:write:{boot_var_name}"))?;

            let current_order = read_boot_order(self.platform.firmware())?;
            let mut new_order = Vec::with_capacity(current_order.len() + 1);
            new_order.push(deckboot_boot_num);
            for num in current_order {
                if num != deckboot_boot_num
                    && !new_order.contains(&num)
                    && !existing_entries
                        .iter()
                        .any(|entry| entry.boot_num == num && entry.is_ephemeral)
                {
                    new_order.push(num);
                }
            }
            audit.intent("nvram:write:BootOrder")?;
            self.platform.firmware().write_var(
                EFI_GLOBAL_VARIABLE_GUID_STR,
                "BootOrder",
                EFI_VARIABLE_NV_BS_RT,
                &encode_boot_order(&new_order),
            )?;

            audit.record(format!("nvram:write:BootOrder={new_order:?}"))?;
            audit.intent("service:deploy")?;
            let deployed = self
                .platform
                .service()
                .deploy_helper_and_units(request.enable_boot_guard)?;

            audit.record(format!(
                "service:deploy:boot_guard={}",
                deployed.boot_guard_enabled
            ))?;
            audit.intent("state:write:install_state.json")?;
            self.save_expected_efi_hash(&efi_sha256)?;
            audit.record("state:write:install_state.json".into())?;
            audit.details = format!("Installed DeckBoot onto Host ESP {}", esp.mount_path);
            Ok(InstallReport {
                host_esp_path: esp.mount_path,
                installed_efi_path,
                efi_sha256,
                deckboot_boot_num,
                boot_order: new_order,
                boot_guard_enabled: deployed.boot_guard_enabled,
                deployed_helper_dir: deployed.helper_dir,
                deployed_units: deployed.units,
            })
        })
    }

    /// Executes safe uninstall enforcing strict restore-before-delete ordering (ADR-0007):
    /// 1. Verifies at least one valid native OS Firmware Boot Entry exists (refuses to orphan!)
    /// 2. Restores native `BootOrder` FIRST (aborting all deletions if this fails!)
    /// 3. Deletes DeckBoot's `BootXXXX` entry and any stale Ephemeral Boot Slot
    /// 4. Removes `<host_esp>/EFI/deckboot/`
    /// 5. Removes OS service/guard units and `/opt/deckboot/` (optionally keeping snapshots)
    pub fn uninstall(&self, request: UninstallRequest) -> Result<UninstallReport, HelperError> {
        self.audited("uninstall", |audit| {
        let candidates = self.platform.probe().probe_esp_candidates()?;
        let esp = select_host_esp(&candidates).map_err(|detail|HelperError::HostEspInvalid {detail})?;
        crate::snapshots::require_committed(self,&esp)?;
        let fw = self.platform.firmware();
        let entries = enumerate_boot_entries(fw,Some(&esp))?;
        let native_nums = verified_native_slots(self.platform.esp(),&esp,&entries);

        if native_nums.is_empty() {
            return Err(HelperError::NoNativeBootEntry {
                detail: "cannot safely uninstall DeckBoot because no valid active native OS BootXXXX entry exists to restore".to_string(),
            });
        }

        let deckboot_nums: Vec<u16> = entries
            .iter()
            .filter(|e| e.is_deckboot)
            .map(|e| e.boot_num)
            .collect();
        let ephemeral_nums: Vec<u16> = entries
            .iter()
            .filter(|e| e.is_ephemeral)
            .map(|e| e.boot_num)
            .collect();

        let current_order = read_boot_order(self.platform.firmware())?;
        let mut restored_order: Vec<u16> = current_order
            .into_iter()
            .filter(|n| !deckboot_nums.contains(n) && !ephemeral_nums.contains(n))
            .collect();

        // Ensure at least one valid native OS entry is present in restored BootOrder.
        if !restored_order.iter().any(|n| native_nums.contains(n)) {
            let mut prefixed = native_nums.clone();
            for n in restored_order {
                if !prefixed.contains(&n) {
                    prefixed.push(n);
                }
            }
            restored_order = prefixed;
        }

        // CRITICAL INVARIANT: Persist restored BootOrder BEFORE deleting anything!
        audit.intent("nvram:write:BootOrder")?;
        self.platform.firmware().write_var(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "BootOrder",
            EFI_VARIABLE_NV_BS_RT,
            &encode_boot_order(&restored_order),
        )?;

        audit.record(format!("nvram:write:BootOrder={restored_order:?}"))?;
        let actual = read_boot_order(fw)?;
        let current_entries = enumerate_boot_entries(fw,Some(&esp))?;
        if actual != restored_order || !verified_native_slots(self.platform.esp(),&esp,&current_entries)
            .iter().any(|num| actual.contains(num) && native_nums.contains(num)) {
            return Err(HelperError::FirmwareIo {detail:"failed to verify restored BootOrder with a usable native loader".into()});
        }
        for num in deckboot_nums.iter().chain(&ephemeral_nums) {
            if !current_entries.iter().any(|e| e.boot_num==*num && (e.is_deckboot || e.is_ephemeral) && entries.contains(e)) {
                return Err(HelperError::FirmwareIo { detail:format!("ownership of Boot{num:04X} changed during uninstall")});
            }
        }
        if crate::diagnostics::read_boot_next(fw)?.is_some_and(|n| deckboot_nums.contains(&n)||ephemeral_nums.contains(&n)) {
            audit.intent("nvram:delete:BootNext")?;
            fw.delete_var(EFI_GLOBAL_VARIABLE_GUID_STR,"BootNext")?;
            audit.record("nvram:delete:BootNext".into())?;
            if fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR,"BootNext")?.is_some() {
                return Err(HelperError::FirmwareIo {detail:"failed to verify BootNext removal".into()});
            }
        }
        for &num in deckboot_nums.iter().chain(&ephemeral_nums) {
            audit.intent(format!("nvram:delete:Boot{num:04X}"))?;
            fw.delete_var(EFI_GLOBAL_VARIABLE_GUID_STR, &format_boot_var_name(num))?;
            audit.record(format!("nvram:delete:Boot{num:04X}"))?;
        }

        audit.intent("esp:remove:EFI/deckboot")?;
        let removed_esp_dir = self.platform.esp().remove_deckboot_dir(&esp)?;
        if removed_esp_dir { audit.record("esp:remove:EFI/deckboot".into())?; }
        audit.intent("state:remove:install_state.json")?;
        self.clear_expected_efi_hash()?;
        audit.record("state:remove:install_state.json".into())?;
        audit.intent("service:remove")?;
        let service = self.platform.service();
        let removed_svc = match service.remove_service_and_helper(request.keep_snapshots) {
            Ok(info) => info,
            Err(error) => {
                // A later cleanup step (e.g. stopping the socket) can fail after disabling the guard.
                let observed = match service.is_boot_guard_enabled() {
                    Ok(enabled) => enabled.to_string(),
                    Err(err) => format!("unknown ({err})"),
                };
                audit.record(format!("service:guard:enabled={observed} after failed removal"))?;
                return Err(error);
            }
        };

        let report = UninstallReport {
            restored_boot_order: restored_order,
            removed_deckboot_boot_num: deckboot_nums.first().copied(),
            removed_ephemeral_boot_num: ephemeral_nums.first().copied(),
            removed_esp_dir,
            removed_units: removed_svc.removed_units,
            removed_helper_dir: removed_svc.removed_helper_dir,
            cleanup_pending_reboot: removed_svc.cleanup_pending_reboot,
            snapshots_preserved: removed_svc.snapshots_preserved,
        };
        audit.record(format!("service:remove:{:?}:keep_snapshots={}:removed_helper_dir={}:cleanup_pending_reboot={}", report.removed_units, report.snapshots_preserved, report.removed_helper_dir, report.cleanup_pending_reboot))?;
        Ok(report)
        })
    }

    /// Enables or disables the optional Boot Guard service without altering other OS boot entries.
    pub fn set_boot_guard(&self, enabled: bool) -> Result<BootGuardReport, HelperError> {
        self.audited("set_boot_guard", |audit| {
            let service = self.platform.service();
            // Disabling the service must never depend on a healthy or writable ESP.
            let prepare = || -> Result<_, HelperError> {
                let candidates = self.platform.probe().probe_esp_candidates()?;
                let esp = select_host_esp(&candidates)
                    .map_err(|detail| HelperError::HostEspInvalid { detail })?;
                crate::snapshots::require_committed(self, &esp)?;
                let previous = self
                    .platform
                    .esp()
                    .read_deckboot_file(&esp, DECKBOOT_CONFIG_FILENAME)?;
                let text = match previous {
                    Some(data) => {
                        String::from_utf8(data).map_err(|e| HelperError::InvalidConfig {
                            detail: e.to_string(),
                        })?
                    }
                    None => boot_config::BootConfig::default().to_toml(),
                };
                let updated = guard_config::<P>(&esp, &text, enabled, None)?;
                Ok((esp, (text != updated).then_some(updated)))
            };
            let prepared = enabled.then(prepare).transpose()?;
            let was_enabled = enabled && service.is_boot_guard_enabled()?;
            audit.intent(format!("service:guard:enabled={enabled}"))?;
            let mut report = service.set_boot_guard_enabled(enabled)?;
            if report.enabled != enabled || service.is_boot_guard_enabled()? != enabled {
                return Err(HelperError::ServiceIo {
                    detail: format!("Boot Guard did not reach enabled={enabled}"),
                });
            }
            audit.record(format!(
                "service:{}:enabled={}",
                report.unit_name, report.enabled
            ))?;
            let sync = prepared
                .map(Ok)
                .unwrap_or_else(prepare)
                .and_then(|(esp, updated)| {
                    if let Some(text) = updated {
                        let hash = sha256_hex(text.as_bytes());
                        audit.write_esp(
                            self.platform.esp(),
                            &esp,
                            DECKBOOT_CONFIG_FILENAME,
                            text.as_bytes(),
                            &hash,
                        )?;
                    }
                    Ok(())
                });
            match sync {
                Ok(()) => report.config_synced = true,
                Err(err) if !enabled => {
                    audit.details = format!(
                        "Boot Guard disabled. Host ESP configuration not synchronized: {err}"
                    );
                    report.warning = Some(audit.details.clone());
                }
                Err(err) => {
                    if !was_enabled {
                        audit.intent("service:revert:enabled=false")?;
                        service.set_boot_guard_enabled(false)?;
                        audit.record("service:reverted:enabled=false".into())?;
                    }
                    return Err(err);
                }
            }
            Ok(report)
        })
    }

    /// Validates and atomically writes `<host_esp>/EFI/deckboot/deckboot.toml`.
    pub fn write_config(&self, toml_content: &str) -> Result<WriteConfigReport, HelperError> {
        self.audited("write_config", |audit| {
            let candidates = self.platform.probe().probe_esp_candidates()?;
            let esp = select_host_esp(&candidates)
                .map_err(|detail| HelperError::HostEspInvalid { detail })?;
            crate::snapshots::require_committed(self, &esp)?;

            let config = guard_config::<P>(
                &esp,
                toml_content,
                self.platform.service().is_boot_guard_enabled()?,
                None,
            )?;
            let bytes = config.as_bytes();
            let sha256 = sha256_hex(bytes);
            let config_path = audit.write_esp(
                self.platform.esp(),
                &esp,
                DECKBOOT_CONFIG_FILENAME,
                bytes,
                &sha256,
            )?;

            Ok(WriteConfigReport {
                config_path,
                bytes_written: bytes.len() as u64,
                sha256,
            })
        })
    }
}

impl<P: HelperPlatform + Send + Sync> HelperDispatch for HelperCore<P> {
    fn preflight(&self) -> Result<PreflightReport, HelperError> {
        HelperCore::preflight(self)
    }

    fn status(&self) -> Result<HelperStatus, HelperError> {
        HelperCore::status(self)
    }

    fn install(&self, request: InstallRequest) -> Result<InstallReport, HelperError> {
        HelperCore::install(self, request)
    }

    fn uninstall(&self, request: UninstallRequest) -> Result<UninstallReport, HelperError> {
        HelperCore::uninstall(self, request)
    }

    fn set_boot_guard(&self, enabled: bool) -> Result<BootGuardReport, HelperError> {
        HelperCore::set_boot_guard(self, enabled)
    }

    fn write_config(&self, toml_content: &str) -> Result<WriteConfigReport, HelperError> {
        HelperCore::write_config(self, toml_content)
    }

    fn read_audit_log(&self, limit: Option<u32>) -> Result<AuditLogReport, HelperError> {
        HelperCore::read_audit_log(self, limit)
    }

    fn run_diagnostics(&self) -> Result<DiagnosticsReport, HelperError> {
        HelperCore::run_diagnostics(self)
    }

    fn run_boot_guard(&self, force: bool) -> Result<BootGuardRunReport, HelperError> {
        HelperCore::run_boot_guard(self, force)
    }

    fn repair_steamos_entry(&self, confirmed: bool) -> Result<RepairSteamOsReport, HelperError> {
        HelperCore::repair_steamos_entry(self, confirmed)
    }

    fn create_snapshot(&self, reason: Option<String>) -> Result<SnapshotSummary, HelperError> {
        HelperCore::create_snapshot(self, reason)
    }

    fn list_snapshots(&self) -> Result<SnapshotListReport, HelperError> {
        HelperCore::list_snapshots(self)
    }

    fn rollback_snapshot(
        &self,
        snapshot_id: &str,
        confirmed: bool,
    ) -> Result<RollbackSnapshotReport, HelperError> {
        HelperCore::rollback_snapshot(self, snapshot_id, confirmed)
    }
}

/// Validates that `bytes` is a bounded, structurally valid x86_64 PE32+ UEFI Application binary.
pub fn validate_uefi_pe32_plus(bytes: &[u8]) -> Result<(), HelperError> {
    if bytes.is_empty() || bytes.len() > MAX_EFI_BYTES {
        return Err(HelperError::InvalidEfiImage {
            detail: format!(
                "EFI image size {} bytes is outside permitted range (1..={MAX_EFI_BYTES})",
                bytes.len()
            ),
        });
    }
    uefi_pe_sections(bytes, bytes.len() as u64).map(|_| ())
}

fn uefi_pe_sections(bytes: &[u8], file_size: u64) -> Result<&[u8], HelperError> {
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return Err(HelperError::InvalidEfiImage {
            detail: "missing DOS MZ header".to_string(),
        });
    }

    let pe_offset = usize::try_from(u32::from_le_bytes([
        bytes[0x3C],
        bytes[0x3D],
        bytes[0x3E],
        bytes[0x3F],
    ]))
    .map_err(|_| HelperError::InvalidEfiImage {
        detail: "invalid PE header offset".to_string(),
    })?;

    if pe_offset < 0x40
        || pe_offset
            .checked_add(24)
            .is_none_or(|end| end > bytes.len())
        || &bytes[pe_offset..pe_offset + 4] != b"PE\0\0"
    {
        return Err(HelperError::InvalidEfiImage {
            detail: "missing PE\\0\\0 signature".to_string(),
        });
    }

    let machine = u16::from_le_bytes([bytes[pe_offset + 4], bytes[pe_offset + 5]]);
    if machine != 0x8664 {
        return Err(HelperError::InvalidEfiImage {
            detail: format!("expected x86_64 COFF machine 0x8664, found 0x{machine:04X}"),
        });
    }

    let opt_size = usize::from(u16::from_le_bytes([
        bytes[pe_offset + 20],
        bytes[pe_offset + 21],
    ]));
    let opt_offset = pe_offset + 24;
    if opt_size < 70
        || opt_offset
            .checked_add(opt_size)
            .is_none_or(|end| end > bytes.len())
    {
        return Err(HelperError::InvalidEfiImage {
            detail: "truncated PE32+ optional header".to_string(),
        });
    }

    let opt_magic = u16::from_le_bytes([bytes[opt_offset], bytes[opt_offset + 1]]);
    if opt_magic != 0x020B {
        return Err(HelperError::InvalidEfiImage {
            detail: format!("expected PE32+ magic 0x020B, found 0x{opt_magic:04X}"),
        });
    }

    let subsystem = u16::from_le_bytes([bytes[opt_offset + 68], bytes[opt_offset + 69]]);
    if subsystem != 10 {
        return Err(HelperError::InvalidEfiImage {
            detail: format!(
                "expected IMAGE_SUBSYSTEM_EFI_APPLICATION (10), found subsystem {subsystem}"
            ),
        });
    }

    boot_config::pe::check_layout(bytes, file_size, opt_offset, opt_size).map_err(|err| {
        HelperError::InvalidEfiImage {
            detail: format!("invalid PE layout: {err:?}"),
        }
    })
}

fn verified_native_slots(
    files: &impl EspBackend,
    esp: &HostEspCandidate,
    entries: &[FirmwareBootEntryInfo],
) -> Vec<u16> {
    entries
        .iter()
        .filter_map(|entry| {
            if !entry.is_native_os || !on_partition(entry.gpt_part_uuid.as_deref(), esp) {
                return None;
            }
            let rel = entry
                .efi_file_path
                .as_ref()?
                .strip_prefix('\\')?
                .replace('\\', "/");
            let (header, size) = files.native_efi_header(esp, &rel).ok()??;
            let sections = uefi_pe_sections(&header, size).ok()?;
            if rel.to_ascii_lowercase().starts_with("efi/linux/")
                && !sections
                    .as_chunks::<40>()
                    .0
                    .iter()
                    .any(|sec| &sec[..8] == b".linux\0\0" && sec[16..20] != [0; 4])
            {
                return None;
            }
            Some(entry.boot_num)
        })
        .collect()
}

fn is_stage_one_loader(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    match lower.split('\\').collect::<Vec<_>>().as_slice() {
        ["", "efi", "steamos", "steamcl.efi"]
        | ["", "efi", "microsoft", "boot", "bootmgfw.efi"] => true,
        ["", "efi", "linux", name] => name.len() > 4 && name.ends_with(".efi"),
        [
            "",
            "efi",
            vendor,
            "shimx64.efi"
            | "grubx64.efi"
            | "systemd-bootx64.efi"
            | "refind_x64.efi"
            | "limine_x64.efi",
        ] => !matches!(
            *vendor,
            "tools" | "deckboot" | "steamos" | "microsoft" | "boot"
        ),
        _ => false,
    }
}

pub(crate) fn hd_matches_host(path: &[u8], esp: &HostEspCandidate) -> bool {
    let mut nodes = path;
    while let Some(header) = nodes.get(..4) {
        let len = usize::from(u16::from_le_bytes([header[2], header[3]]));
        if len < 4 || len > nodes.len() {
            return false;
        }
        if header[..2] == [4, 1] {
            return len == 42
                && nodes[4..8] == esp.partition_number.to_le_bytes()
                && nodes[8..16] == esp.partition_start_lba.to_le_bytes()
                && nodes[16..24] == esp.partition_size_lba.to_le_bytes();
        }
        if header[0] == 3 && matches!(header[1], 5 | 15 | 16 | 26) {
            return false;
        }
        nodes = &nodes[len..];
    }
    false
}

pub(crate) fn validate_config_toml(
    toml_content: &str,
) -> Result<toml_edit::DocumentMut, HelperError> {
    if toml_content.len() > MAX_CONFIG_BYTES {
        return Err(HelperError::InvalidConfig {
            detail: format!(
                "config size {} bytes exceeds maximum {MAX_CONFIG_BYTES} bytes",
                toml_content.len()
            ),
        });
    }
    boot_config::BootConfig::from_toml_str(toml_content).map_err(|e| {
        HelperError::InvalidConfig {
            detail: format!("UEFI configuration error: {e}"),
        }
    })?;
    toml_content
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| HelperError::InvalidConfig {
            detail: format!("TOML syntax error: {e}"),
        })
}

pub(crate) fn choose_deckboot_boot_slot(
    fw: &impl FirmwareBackend,
    existing_nums: &[u16],
) -> Result<u16, HelperError> {
    let order = read_boot_order(fw)?;
    let next = fw
        .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootNext")?
        .map(|rec| decode_boot_next(&rec.data))
        .transpose()
        .map_err(|_| HelperError::FirmwareIo {
            detail: "invalid BootNext slot".into(),
        })?;
    let is_occupied = |n: u16| existing_nums.contains(&n) || order.contains(&n) || next == Some(n);
    // Prefer standard OS range first; skip Insyde firmware range 0x2000..=0x2FFF and keep
    // 0x0080..=0x00FF as last resort since DeckBoot reserves that range for Ephemeral Boot Slot.
    let ranges = [
        0x0000u16..=0x007F,
        0x0100u16..=0x1FFF,
        0x3000u16..=0xFFFF,
        0x0080u16..=0x00FF,
    ];
    for range in ranges {
        for candidate in range {
            // Windows probes a bounded subset of Boot####. Verify actual vacancy before writing.
            if !is_occupied(candidate)
                && fw
                    .read_var(
                        EFI_GLOBAL_VARIABLE_GUID_STR,
                        &format_boot_var_name(candidate),
                    )?
                    .is_none()
            {
                return Ok(candidate);
            }
        }
    }
    Err(HelperError::FirmwareIo {
        detail: "no free UEFI BootXXXX slot available".into(),
    })
}

/// Computes lowercase hex SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Validates a single [`HostEspCandidate`] against ADR-0001 / ADR-0002 Host ESP safety boundaries.
pub fn validate_host_esp_candidate(candidate: &HostEspCandidate) -> Result<(), String> {
    validate_host_identity(candidate)?;
    if !candidate.writable {
        return Err(format!(
            "mount path '{}' is not writable",
            candidate.mount_path
        ));
    }

    Ok(())
}

fn validate_host_identity(candidate: &HostEspCandidate) -> Result<(), String> {
    let normalized_mount = normalize_mount_path(&candidate.mount_path);
    if normalized_mount.is_empty() {
        return Err("empty mount path".to_string());
    }

    // Strictly reject SteamOS A/B Slot EFI mount points (/efi, /boot/efi, or sandbox equivalents).
    if is_forbidden_efi_mount(&normalized_mount) {
        return Err(format!(
            "mount path '{}' points to forbidden A/B Slot EFI (/efi or /boot/efi)",
            candidate.mount_path
        ));
    }

    if let Some(ref label) = candidate.part_label
        && is_steamos_ab_slot_label(label)
    {
        return Err(format!(
            "partition label '{label}' is a SteamOS A/B Slot EFI (efi-A/efi-B)"
        ));
    }

    if let Some(ref dev) = candidate.device_path
        && is_steamos_ab_slot_device(dev)
    {
        return Err(format!(
            "device path '{dev}' refers to a SteamOS A/B Slot EFI (efi-A/efi-B)"
        ));
    }

    let normalized_type = candidate
        .part_type_guid
        .as_deref()
        .map(strip_guid_braces_lowercase);
    if normalized_type.as_deref() != Some(GPT_ESP_TYPE_GUID) {
        return Err(format!(
            "partition type GUID {:?} is not standard GPT EFI System Partition ({GPT_ESP_TYPE_GUID})",
            candidate.part_type_guid
        ));
    }

    let Some(ref uuid_str) = candidate.part_uuid else {
        return Err("missing GPT unique partition UUID".to_string());
    };
    let parsed_guid = parse_uefi_guid(uuid_str).map_err(|e| e.to_string())?;
    if parsed_guid == [0u8; 16] {
        return Err("GPT unique partition UUID is all zeroes".to_string());
    }

    if candidate.partition_number == 0 {
        return Err("partition_number must be >= 1".to_string());
    }

    if candidate.partition_start_lba == 0
        || candidate.partition_size_lba == 0
        || candidate
            .partition_start_lba
            .checked_add(candidate.partition_size_lba)
            .is_none()
    {
        return Err("invalid GPT partition geometry".to_string());
    }

    let dev = candidate
        .device_path
        .as_deref()
        .ok_or("missing host device")?;
    // Live probes additionally verify the actual bus, OS disk and mount identity.
    // A sandbox may remap a verified Volume GUID to a temporary directory.
    let windows = crate::windows_logic::volume_device_open_path(dev).is_ok_and(|path| path == dev);
    let steamos = normalized_mount.ends_with("/esp")
        && dev
            .strip_prefix("/dev/")
            .and_then(|name| name.rsplit_once('p'))
            .is_some_and(|(disk, number)| {
                let digits = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
                number.parse::<u32>() == Ok(candidate.partition_number)
                    && (disk.strip_prefix("mmcblk").is_some_and(digits)
                        || disk
                            .strip_prefix("nvme")
                            .and_then(|v| v.split_once('n'))
                            .is_some_and(|(controller, namespace)| {
                                digits(controller) && digits(namespace)
                            }))
            });
    if !windows && !steamos {
        return Err(format!(
            "unverified internal ESP device '{dev}' or mount '{normalized_mount}'"
        ));
    }

    Ok(())
}

pub(crate) fn select_host_esp(candidates: &[HostEspCandidate]) -> Result<HostEspCandidate, String> {
    let mut valid = Vec::new();
    let mut rejections = Vec::new();

    for cand in candidates {
        match validate_host_identity(cand) {
            Ok(()) => valid.push(cand),
            Err(reason) => rejections.push(format!("'{}': {reason}", cand.mount_path)),
        }
    }

    if valid.is_empty() {
        if rejections.is_empty() {
            return Err("no mounted ESP candidates detected".to_string());
        }
        return Err(format!(
            "all candidate partitions rejected ({})",
            rejections.join("; ")
        ));
    }

    if valid.len() == 1 {
        validate_host_esp_candidate(valid[0])?;
        return Ok(valid[0].clone());
    }

    Err(format!(
        "ambiguous Host ESP candidates ({})",
        valid
            .iter()
            .map(|c| c.mount_path.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

pub(crate) fn read_secure_boot_state(
    fw: &impl FirmwareBackend,
) -> Result<SecureBootState, HelperError> {
    match fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "SecureBoot")? {
        Some(rec) if !rec.data.is_empty() => match rec.data[0] {
            0 => Ok(SecureBootState::Disabled),
            1 => Ok(SecureBootState::Enabled),
            _ => Ok(SecureBootState::Unknown),
        },
        _ => Ok(SecureBootState::Unknown),
    }
}

pub(crate) fn read_boot_order(fw: &impl FirmwareBackend) -> Result<Vec<u16>, HelperError> {
    match fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootOrder")? {
        Some(rec) => decode_boot_order(&rec.data).map_err(|e| HelperError::FirmwareIo {
            detail: format!("failed to decode BootOrder: {e:?}"),
        }),
        None => Ok(Vec::new()),
    }
}

pub(crate) fn on_partition(uuid: Option<&str>, esp: &HostEspCandidate) -> bool {
    uuid.zip(esp.part_uuid.as_deref()).is_some_and(|(a, b)| {
        a.trim_matches(['{', '}'])
            .eq_ignore_ascii_case(b.trim_matches(['{', '}']))
    })
}

pub(crate) fn enumerate_boot_entries(
    fw: &impl FirmwareBackend,
    host: Option<&HostEspCandidate>,
) -> Result<Vec<FirmwareBootEntryInfo>, HelperError> {
    let mut nums = fw.list_boot_vars()?;
    nums.sort_unstable();
    nums.dedup();

    let mut out = Vec::with_capacity(nums.len());
    for boot_num in nums {
        let var_name = format_boot_var_name(boot_num);
        let Some(rec) = fw.read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &var_name)? else {
            continue;
        };
        let Ok(opt) = EfiLoadOption::decode(&rec.data) else {
            continue;
        };

        let active = opt.is_active_boot();
        let is_firmware_generic = (0x2000..=0x2FFF).contains(&boot_num);
        let is_ephemeral = !is_firmware_generic && opt.is_ephemeral();
        let (guid_bytes, efi_file_path) =
            extract_load_option_gpt_uuid_and_path(&opt.file_path_list);
        let gpt_part_uuid = guid_bytes.map(|g| format_uefi_guid(&g));
        let own_path = efi_file_path
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case(DECKBOOT_EFI_UEFI_PATH));
        let on_host = host.is_some_and(|esp| {
            on_partition(gpt_part_uuid.as_deref(), esp) && hd_matches_host(&opt.file_path_list, esp)
        });
        let is_deckboot = active
            && !is_firmware_generic
            && !is_ephemeral
            && opt.description == NVRAM_BOOT_LABEL
            && own_path
            && on_host;
        let is_native_os = active
            && !own_path
            && !is_ephemeral
            && !is_firmware_generic
            && efi_file_path.as_deref().is_some_and(is_stage_one_loader)
            && on_host;

        out.push(FirmwareBootEntryInfo {
            boot_num,
            active,
            description: opt.description,
            gpt_part_uuid,
            efi_file_path,
            is_deckboot,
            is_ephemeral,
            is_firmware_generic,
            is_native_os,
        });
    }
    Ok(out)
}

pub(crate) fn read_boot_handoff(
    fw: &impl FirmwareBackend,
) -> Result<BootHandoffSummary, HelperError> {
    let read_str = |guid: &str, name: &str| -> Result<Option<String>, HelperError> {
        Ok(fw
            .read_var(guid, name)?
            .filter(|rec| rec.attributes == boot_config::boot_option::EFI_VARIABLE_VOLATILE_BS_RT)
            .and_then(|rec| decode_handoff_string(&rec.data)))
    };
    let read_u64 = |guid: &str, name: &str| -> Result<Option<u64>, HelperError> {
        Ok(fw
            .read_var(guid, name)?
            .filter(|rec| rec.attributes == boot_config::boot_option::EFI_VARIABLE_VOLATILE_BS_RT)
            .and_then(|rec| decode_handoff_u64_decimal(&rec.data)))
    };

    let deckboot_version = read_str(DECKBOOT_HANDOFF_VENDOR_GUID_STR, DECKBOOT_VAR_VERSION)?;
    let source = read_str(DECKBOOT_HANDOFF_VENDOR_GUID_STR, DECKBOOT_VAR_SOURCE)?;
    let target_id = read_str(DECKBOOT_HANDOFF_VENDOR_GUID_STR, DECKBOOT_VAR_TARGET_ID)?;
    let target_part_uuid = read_str(
        DECKBOOT_HANDOFF_VENDOR_GUID_STR,
        DECKBOOT_VAR_TARGET_PART_UUID,
    )?;
    let device_part_uuid = read_str(
        DECKBOOT_HANDOFF_VENDOR_GUID_STR,
        DECKBOOT_VAR_DEVICE_PART_UUID,
    )?;
    let time_init_usec = read_u64(
        DECKBOOT_HANDOFF_VENDOR_GUID_STR,
        DECKBOOT_VAR_TIME_INIT_USEC,
    )?
    .or(read_u64(
        UAPI_LOADER_VENDOR_GUID_STR,
        UAPI_VAR_LOADER_TIME_INIT_USEC,
    )?);
    let time_exec_usec = read_u64(
        DECKBOOT_HANDOFF_VENDOR_GUID_STR,
        DECKBOOT_VAR_TIME_EXEC_USEC,
    )?
    .or(read_u64(
        UAPI_LOADER_VENDOR_GUID_STR,
        UAPI_VAR_LOADER_TIME_EXEC_USEC,
    )?);
    let uapi_loader_info = read_str(UAPI_LOADER_VENDOR_GUID_STR, UAPI_VAR_LOADER_INFO)?;
    let uapi_device_part_uuid = read_str(
        UAPI_LOADER_VENDOR_GUID_STR,
        UAPI_VAR_LOADER_DEVICE_PART_UUID,
    )?;

    let booted_via_deckboot = deckboot_version.is_some()
        || source.is_some()
        || uapi_loader_info
            .as_deref()
            .is_some_and(|info| info.split_whitespace().next() == Some("DeckBoot"));

    Ok(BootHandoffSummary {
        booted_via_deckboot,
        deckboot_version,
        source,
        target_id,
        target_part_uuid,
        device_part_uuid,
        time_init_usec,
        time_exec_usec,
        uapi_loader_info,
        uapi_device_part_uuid,
    })
}

pub(crate) fn normalize_mount_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "/" {
        return "/".to_string();
    }
    trimmed.trim_end_matches('/').to_string()
}

pub(crate) fn is_forbidden_efi_mount(normalized_mount: &str) -> bool {
    let lower = normalized_mount.to_ascii_lowercase();
    lower == "/efi"
        || lower == "/boot/efi"
        || lower.ends_with("/efi")
        || lower.ends_with("/boot/efi")
}

pub(crate) fn is_steamos_ab_slot_label(label: &str) -> bool {
    let lower = label.trim().to_ascii_lowercase();
    lower == "efi-a"
        || lower == "efi-b"
        || lower.starts_with("efi-a-")
        || lower.starts_with("efi-b-")
}

pub(crate) fn is_steamos_ab_slot_device(dev: &str) -> bool {
    let lower = dev.to_ascii_lowercase();
    lower.contains("efi-a")
        || lower.contains("efi-b")
        || lower.contains("/by-partsets/a/efi")
        || lower.contains("/by-partsets/b/efi")
        || lower.contains("/by-partsets/self/efi")
        || lower.contains("/by-partsets/other/efi")
}

fn strip_guid_braces_lowercase(raw: &str) -> String {
    raw.trim()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or(raw.trim())
        .to_ascii_lowercase()
}
