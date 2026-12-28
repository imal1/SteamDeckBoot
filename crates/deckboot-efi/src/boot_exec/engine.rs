//! Pure `no_std` execution orchestrator for Chainload, BootNext, Ephemeral Boot Slot cleanup,
//! Volatile Boot Handoff Metadata, and Reboot-to-BIOS.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use boot_config::boot_option::{
    EFI_GLOBAL_VARIABLE_GUID, EFI_VARIABLE_NV_BS_RT, EfiLoadOption, choose_ephemeral_boot_slot,
    decode_boot_next, decode_boot_order, decode_u64_le, encode_boot_next, encode_boot_order,
    encode_u64_le, extract_load_option_gpt_uuid_and_path, format_boot_var_name,
    os_indications_supports_boot_to_fw_ui, os_indications_with_boot_to_fw_ui, parse_boot_var_name,
};
use boot_config::handoff::{
    BootHandoffPayload, HandoffSource, assert_volatile_only_attrs, build_handoff_variables,
};

use crate::boot_exec::backend::{BackendError, BackendErrorKind, BootExecBackend, ResetKind};
use crate::boot_exec::preference::{BootMethod, BootMethodPreferenceStore};
use crate::discovery::{BootTarget, canonical_uefi_path_key};

const VAR_BOOT_NEXT: &str = "BootNext";
const VAR_BOOT_ORDER: &str = "BootOrder";
const VAR_OS_INDICATIONS_SUPPORTED: &str = "OsIndicationsSupported";
const VAR_OS_INDICATIONS: &str = "OsIndications";

/// Audit summary of startup Ephemeral Boot Slot cleanup (ADR-0005).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EphemeralCleanupReport {
    /// Sorted list of removed DeckBoot ephemeral `BootXXXX` slot numbers.
    pub removed_slots: Vec<u16>,
    /// True if `BootNext` pointed to a removed ephemeral slot and was cleared.
    pub cleared_boot_next: bool,
    /// Ephemeral slot numbers defensively pruned from `BootOrder` (if any).
    pub pruned_from_boot_order: Vec<u16>,
    /// Non-fatal diagnostics encountered during cleanup.
    pub warnings: Vec<String>,
}

/// Scans `EFI_GLOBAL_VARIABLE` `BootXXXX` entries on Boot Manager startup and removes any
/// leftover DeckBoot exclusive Ephemeral Boot Slots (`DeckBoot-Temp` + magic signature).
///
/// Strictly preserves all non-ephemeral entries (including SteamOS, Windows, DeckBoot,
/// Insyde `Boot2001..2003`, and unrelated `BootNext` pointers).
pub fn cleanup_ephemeral_boot_slots<B: BootExecBackend>(backend: &mut B) -> EphemeralCleanupReport {
    let mut report = EphemeralCleanupReport::default();

    let names = match backend.list_variable_names(EFI_GLOBAL_VARIABLE_GUID) {
        Ok(names) => names,
        Err(err) => {
            report.warnings.push(format!(
                "failed to enumerate global UEFI variables: {}",
                err.message
            ));
            return report;
        }
    };

    let mut ephemeral_slots = Vec::new();
    for name in &names {
        let Some(boot_num) = parse_boot_var_name(name) else {
            continue;
        };
        if (0x2000..=0x2fff).contains(&boot_num) {
            continue;
        }
        let raw = match backend.get_variable(EFI_GLOBAL_VARIABLE_GUID, name) {
            Ok(Some((data, _))) => data,
            Ok(None) => continue,
            Err(err) => {
                report.warnings.push(format!(
                    "failed to read {name} during ephemeral cleanup: {}",
                    err.message
                ));
                continue;
            }
        };
        if let Ok(option) = EfiLoadOption::decode(&raw)
            && option.is_ephemeral()
        {
            ephemeral_slots.push(boot_num);
        }
    }

    ephemeral_slots.sort_unstable();
    ephemeral_slots.dedup();
    if ephemeral_slots.is_empty() {
        return report;
    }

    let (mut order, next) = match boot_references(backend) {
        Ok(refs) => refs,
        Err(err) => {
            report.warnings.push(err.message);
            return report;
        }
    };
    if next.is_some_and(|num| ephemeral_slots.contains(&num)) {
        if let Err(err) = backend.delete_variable(EFI_GLOBAL_VARIABLE_GUID, VAR_BOOT_NEXT) {
            report
                .warnings
                .push(format!("failed to clear BootNext: {}", err.message));
            return report;
        }
        report.cleared_boot_next = true;
    }

    let pruned: Vec<_> = order
        .iter()
        .copied()
        .filter(|slot| ephemeral_slots.contains(slot))
        .collect();
    if !pruned.is_empty() {
        order.retain(|slot| !ephemeral_slots.contains(slot));
        if let Err(err) = backend.set_variable(
            EFI_GLOBAL_VARIABLE_GUID,
            VAR_BOOT_ORDER,
            EFI_VARIABLE_NV_BS_RT,
            &encode_boot_order(&order),
        ) {
            report.warnings.push(format!(
                "failed to prune ephemeral slot from BootOrder: {}",
                err.message
            ));
            return report;
        }
    }
    // Never leave a dangling persistent reference that could promote a future temporary slot.
    if !matches!(boot_references(backend), Ok((actual, pending)) if actual == order && pending.is_none_or(|num| !ephemeral_slots.contains(&num)))
    {
        report.warnings.push(String::from(
            "could not verify BootOrder/BootNext after cleanup",
        ));
        return report;
    }
    report.pruned_from_boot_order = pruned;

    // Delete each identified ephemeral BootXXXX variable.
    for slot in ephemeral_slots {
        let var_name = format_boot_var_name(slot);
        if !matches!(backend.get_variable(EFI_GLOBAL_VARIABLE_GUID,&var_name),
            Ok(Some((raw,_))) if EfiLoadOption::decode(&raw).is_ok_and(|opt| opt.is_ephemeral()))
        {
            report
                .warnings
                .push(format!("cannot confirm ownership of {var_name}"));
            continue;
        }
        match backend.delete_variable(EFI_GLOBAL_VARIABLE_GUID, &var_name) {
            Ok(()) => report.removed_slots.push(slot),
            Err(err) => report.warnings.push(format!(
                "failed to delete ephemeral slot {var_name}: {}",
                err.message
            )),
        }
    }

    report
}

/// Session context shared across Chainload and BootNext execution requests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BootExecContext {
    pub version: String,
    pub time_init_usec: u64,
    pub loader_features: u64,
}

impl BootExecContext {
    #[must_use]
    pub fn new(version: impl Into<String>, time_init_usec: u64) -> Self {
        Self {
            version: version.into(),
            time_init_usec,
            loader_features: 0,
        }
    }
}

/// Summary of volatile Boot Handoff Metadata variables written before OS control transfer.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HandoffWriteReport {
    pub written_count: usize,
    pub time_exec_usec: u64,
    pub warnings: Vec<String>,
}

/// Stage at which a synchronous Chainload Path attempt failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChainloadStage {
    BuildDevicePath,
    LoadImage,
    StartImage,
}

/// Structured, non-fatal error returned when Chainload Path fails synchronously.
///
/// Designed for `#7` UI error banners offering one-click switch + persist to BootNext Path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChainloadError {
    pub stage: ChainloadStage,
    pub target_id: String,
    pub target_label: String,
    pub target_path: String,
    pub backend_error: BackendError,
    pub message: String,
    pub can_fallback_to_bootnext: bool,
}

/// Outcome returned when `execute_chainload` completes without transferring control permanently.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChainloadOutcome {
    /// Target image ran and exited back to DeckBoot with `Status::SUCCESS`; handle was unloaded.
    ReturnedToMenu {
        handoff: HandoffWriteReport,
        full_device_path: Vec<u8>,
    },
}

/// Writes all UAPI Boot Loader Interface + DeckBoot independent volatile handoff variables.
///
/// Enforces the hard zero-NVRAM-wear invariant (`assert_volatile_only_attrs`) prior to every
/// `set_variable` call.
pub fn write_volatile_handoff<B: BootExecBackend>(
    backend: &mut B,
    target: &BootTarget,
    ctx: &BootExecContext,
    source: HandoffSource,
) -> HandoffWriteReport {
    let time_exec_usec = backend.current_time_usec().max(ctx.time_init_usec);
    let payload = BootHandoffPayload {
        version: ctx.version.clone(),
        source,
        loader_device_part_uuid: backend.loader_device_part_uuid(),
        target_id: target.id.clone(),
        target_part_uuid: target.partition.part_uuid_str.clone(),
        time_init_usec: ctx.time_init_usec,
        time_exec_usec,
        loader_features: ctx.loader_features,
    };

    let mut report = HandoffWriteReport {
        written_count: 0,
        time_exec_usec,
        warnings: Vec::new(),
    };

    for var in build_handoff_variables(&payload) {
        if let Err(attr_err) = assert_volatile_only_attrs(var.attributes) {
            report.warnings.push(format!(
                "refused to write non-volatile handoff variable {}: {attr_err:?}",
                var.name
            ));
            continue;
        }
        match backend.set_variable(var.vendor.guid_bytes(), var.name, var.attributes, &var.data) {
            Ok(()) => report.written_count += 1,
            Err(err) => report.warnings.push(format!(
                "failed to write volatile handoff variable {}: {}",
                var.name, err.message
            )),
        }
    }

    report
}

/// Executes the primary **Chainload Path** (ADR-0005):
/// 1. Constructs complete partition + `FilePath` `DevicePath`;
/// 2. Disables the watchdog and loads from the complete device path;
/// 3. Publishes volatile handoff metadata immediately before StartImage;
/// 4. Unloads cleanly on error or return.
pub fn execute_chainload<B: BootExecBackend>(
    backend: &mut B,
    target: &BootTarget,
    ctx: &BootExecContext,
) -> Result<ChainloadOutcome, Box<ChainloadError>> {
    let full_device_path = build_full_device_path(backend, target).map_err(|backend_error| {
        let message = format!(
            "Failed to build UEFI DevicePath for {} ({}): {}",
            target.label, target.file_path, backend_error.message
        );
        Box::new(ChainloadError {
            stage: ChainloadStage::BuildDevicePath,
            target_id: target.id.clone(),
            target_label: target.label.clone(),
            target_path: target.file_path.clone(),
            backend_error,
            message,
            can_fallback_to_bootnext: false,
        })
    })?;

    let _ = backend.disable_watchdog();

    let image_handle = backend
        .load_image_from_device_path(&full_device_path)
        .map_err(|backend_error| {
            let message = format!(
                "Chainload LoadImage failed for {} ({}): {}",
                target.label, target.file_path, backend_error.message
            );
            Box::new(ChainloadError {
                stage: ChainloadStage::LoadImage,
                target_id: target.id.clone(),
                target_label: target.label.clone(),
                target_path: target.file_path.clone(),
                backend_error,
                message,
                can_fallback_to_bootnext: true,
            })
        })?;

    let handoff = write_volatile_handoff(backend, target, ctx, HandoffSource::Chainload);
    match backend.start_image(image_handle) {
        Ok(()) => {
            let _ = backend.unload_image(image_handle);
            Ok(ChainloadOutcome::ReturnedToMenu {
                handoff,
                full_device_path,
            })
        }
        Err(backend_error) => {
            let _ = backend.unload_image(image_handle);
            // Never erase persistent variables or values replaced by the child.
            let payload = BootHandoffPayload {
                version: ctx.version.clone(),
                source: HandoffSource::Chainload,
                loader_device_part_uuid: backend.loader_device_part_uuid(),
                target_id: target.id.clone(),
                target_part_uuid: target.partition.part_uuid_str.clone(),
                time_init_usec: ctx.time_init_usec,
                time_exec_usec: handoff.time_exec_usec,
                loader_features: ctx.loader_features,
            };
            for var in build_handoff_variables(&payload) {
                let guid = var.vendor.guid_bytes();
                if matches!(backend.get_variable(guid,var.name),
                    Ok(Some((data,attrs))) if data==var.data && attrs==var.attributes)
                {
                    let _ = backend.delete_variable(guid, var.name);
                }
            }
            let message = format!(
                "Chainload StartImage failed for {} ({}): {}",
                target.label, target.file_path, backend_error.message
            );
            Err(Box::new(ChainloadError {
                stage: ChainloadStage::StartImage,
                target_id: target.id.clone(),
                target_label: target.label.clone(),
                target_path: target.file_path.clone(),
                backend_error,
                message,
                can_fallback_to_bootnext: true,
            }))
        }
    }
}

pub(crate) fn build_full_device_path<B: BootExecBackend>(
    backend: &mut B,
    target: &BootTarget,
) -> Result<Vec<u8>, BackendError> {
    if target.partition.device_path_bytes.is_empty() {
        return Err(BackendError::new(
            BackendErrorKind::InvalidParameter,
            "target partition has empty DevicePath bytes",
        ));
    }
    backend.build_target_device_path(&target.partition.device_path_bytes, &target.file_path)
}

/// Describes which firmware `BootXXXX` slot was targeted by **BootNext Path**.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BootNextSlotKind {
    /// Matched and reused an existing non-ephemeral firmware `BootXXXX` entry.
    ExistingFirmwareEntry(u16),
    /// Allocated or reused DeckBoot's single exclusive Ephemeral Boot Slot (`DeckBoot-Temp`).
    EphemeralSlot { slot: u16, reused_existing: bool },
}

/// Summary of a prepared or executed **BootNext Path** request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BootNextOutcome {
    pub boot_num: u16,
    pub slot_kind: BootNextSlotKind,
    pub handoff: HandoffWriteReport,
    pub full_device_path: Vec<u8>,
}

/// Structured error returned when preparing or executing **BootNext Path** fails.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BootNextError {
    pub message: String,
    pub backend_error: Option<BackendError>,
}

/// Unified outcome when dispatching via per-target [`BootMethod`] preference.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BootExecutionOutcome {
    Chainload(ChainloadOutcome),
    BootNext(BootNextOutcome),
}

/// Unified error when dispatching via per-target [`BootMethod`] preference.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BootExecutionError {
    Chainload(Box<ChainloadError>),
    BootNext(BootNextError),
}

fn boot_references<B: BootExecBackend>(
    backend: &mut B,
) -> Result<(Vec<u16>, Option<u16>), BootNextError> {
    let mut read = |name| {
        backend
            .get_variable(EFI_GLOBAL_VARIABLE_GUID, name)
            .map_err(|err| BootNextError {
                message: format!("Cannot inspect {name}: {}", err.message),
                backend_error: Some(err),
            })
    };
    let order = read(VAR_BOOT_ORDER)?
        .map(|(raw, _)| decode_boot_order(&raw))
        .transpose()
        .map_err(|_| BootNextError {
            message: String::from("Invalid BootOrder"),
            backend_error: None,
        })?
        .unwrap_or_default();
    let next = read(VAR_BOOT_NEXT)?
        .map(|(raw, _)| decode_boot_next(&raw))
        .transpose()
        .map_err(|_| BootNextError {
            message: String::from("Invalid BootNext"),
            backend_error: None,
        })?;
    Ok((order, next))
}

fn verify_boot_slot<B: BootExecBackend>(
    backend: &mut B,
    name: &str,
    reused: bool,
) -> Result<Option<(Vec<u8>, u32)>, BootNextError> {
    let current = backend
        .get_variable(EFI_GLOBAL_VARIABLE_GUID, name)
        .map_err(|err| BootNextError {
            message: format!("Cannot verify {name}: {}", err.message),
            backend_error: Some(err),
        })?;
    if match &current {
        None => !reused,
        Some((data, _)) => {
            reused && EfiLoadOption::decode(data).is_ok_and(|opt| opt.is_ephemeral())
        }
    } {
        Ok(current)
    } else {
        Err(BootNextError {
            message: format!("{name} ownership changed"),
            backend_error: None,
        })
    }
}

/// Configures NVRAM `BootNext` (reusing a matching existing firmware `BootXXXX` entry when
/// present, or exclusively allocating/reusing DeckBoot's single `DeckBoot-Temp` Ephemeral Boot
/// Slot without modifying `BootOrder`) and writes volatile Boot Handoff Metadata, without
/// invoking system reset yet.
pub fn prepare_bootnext<B: BootExecBackend>(
    backend: &mut B,
    target: &BootTarget,
    ctx: &BootExecContext,
) -> Result<BootNextOutcome, BootNextError> {
    let full_device_path =
        build_full_device_path(backend, target).map_err(|err| BootNextError {
            message: format!(
                "Failed to build UEFI DevicePath for BootNext ({}): {}",
                target.label, err.message
            ),
            backend_error: Some(err),
        })?;

    let var_names = backend
        .list_variable_names(EFI_GLOBAL_VARIABLE_GUID)
        .map_err(|err| BootNextError {
            message: format!("Failed to enumerate UEFI boot entries: {}", err.message),
            backend_error: Some(err),
        })?;

    let mut matching_native_slot: Option<u16> = None;
    let mut occupied_slots: Vec<(u16, bool)> = Vec::new();
    let mut existing_ephemeral_slots: Vec<u16> = Vec::new();
    let mut slot_undo = None;

    for name in &var_names {
        let Some(boot_num) = parse_boot_var_name(name) else {
            continue;
        };
        if (0x2000..=0x2fff).contains(&boot_num) {
            continue;
        }
        let (raw, _) = backend
            .get_variable(EFI_GLOBAL_VARIABLE_GUID, name)
            .map_err(|err| BootNextError {
                message: format!("Cannot inspect {name}: {}", err.message),
                backend_error: Some(err),
            })?
            .ok_or_else(|| BootNextError {
                message: format!("{name} disappeared during enumeration"),
                backend_error: None,
            })?;
        let opt = EfiLoadOption::decode(&raw).map_err(|_| BootNextError {
            message: format!("Cannot identify firmware entry {name}"),
            backend_error: None,
        })?;

        let is_eph = opt.is_ephemeral();
        occupied_slots.push((boot_num, is_eph));
        if is_eph {
            existing_ephemeral_slots.push(boot_num);
        } else if load_option_matches_target(&opt, target, &full_device_path) {
            matching_native_slot = Some(match matching_native_slot {
                Some(prev) => prev.min(boot_num),
                None => boot_num,
            });
        }
    }

    let (boot_num, slot_kind) = if let Some(native_slot) = matching_native_slot {
        (
            native_slot,
            BootNextSlotKind::ExistingFirmwareEntry(native_slot),
        )
    } else {
        let (order, next) = boot_references(backend)?;
        if existing_ephemeral_slots
            .iter()
            .any(|num| order.contains(num))
        {
            return Err(BootNextError {
                message: String::from("Temporary slot still referenced by BootOrder"),
                backend_error: None,
            });
        }
        occupied_slots.extend(order.into_iter().chain(next).map(|num| (num, false)));
        if next.is_some_and(|num| existing_ephemeral_slots.contains(&num)) {
            backend
                .delete_variable(EFI_GLOBAL_VARIABLE_GUID, VAR_BOOT_NEXT)
                .map_err(|err| BootNextError {
                    message: format!("Cannot clear stale BootNext: {}", err.message),
                    backend_error: Some(err),
                })?;
            if boot_references(backend)?.1.is_some() {
                return Err(BootNextError {
                    message: String::from("BootNext was not cleared"),
                    backend_error: None,
                });
            }
        }
        let chosen = choose_ephemeral_boot_slot(&occupied_slots).ok_or_else(|| BootNextError {
            message: String::from(
                "No free UEFI BootXXXX slot available for DeckBoot Ephemeral Boot Slot",
            ),
            backend_error: None,
        })?;
        let reused_existing = existing_ephemeral_slots.contains(&chosen);

        // Re-read the canonical name before modifying a slot. Enumeration may
        // have missed a variable or a firmware update may have replaced it.
        let slot_name = format_boot_var_name(chosen);
        let previous = verify_boot_slot(backend, &slot_name, reused_existing)?;
        for extra in existing_ephemeral_slots {
            if extra != chosen {
                let name = format_boot_var_name(extra);
                verify_boot_slot(backend, &name, true)?;
                backend
                    .delete_variable(EFI_GLOBAL_VARIABLE_GUID, &name)
                    .map_err(|err| BootNextError {
                        message: format!("Cannot remove stale {name}: {}", err.message),
                        backend_error: Some(err),
                    })?;
            }
        }

        let ephemeral_opt = EfiLoadOption::new_ephemeral(full_device_path.clone());
        let encoded = ephemeral_opt.encode().map_err(|err| BootNextError {
            message: format!("Failed to encode ephemeral EFI_LOAD_OPTION: {err:?}"),
            backend_error: None,
        })?;
        backend
            .set_variable(
                EFI_GLOBAL_VARIABLE_GUID,
                &slot_name,
                EFI_VARIABLE_NV_BS_RT,
                &encoded,
            )
            .map_err(|err| BootNextError {
                message: format!(
                    "Failed to write ephemeral boot slot {slot_name}: {}",
                    err.message
                ),
                backend_error: Some(err),
            })?;

        slot_undo = Some((slot_name, previous, encoded));
        (
            chosen,
            BootNextSlotKind::EphemeralSlot {
                slot: chosen,
                reused_existing,
            },
        )
    };

    let boot_next_bytes = encode_boot_next(boot_num);
    if let Err(err) = backend.set_variable(
        EFI_GLOBAL_VARIABLE_GUID,
        VAR_BOOT_NEXT,
        EFI_VARIABLE_NV_BS_RT,
        &boot_next_bytes,
    ) {
        let mut message = format!("Failed to write BootNext=0x{boot_num:04X}: {}", err.message);
        if let Some((name, previous, written)) = slot_undo {
            let restored = matches!(backend.get_variable(EFI_GLOBAL_VARIABLE_GUID,&name),
                Ok(Some((data,_))) if data == written)
                && match previous {
                    Some((raw, attrs)) => {
                        backend.set_variable(EFI_GLOBAL_VARIABLE_GUID, &name, attrs, &raw)
                    }
                    None => backend.delete_variable(EFI_GLOBAL_VARIABLE_GUID, &name),
                }
                .is_ok();
            if !restored {
                message.push_str(&format!("; could not roll back {name}"));
            }
        }
        return Err(BootNextError {
            message,
            backend_error: Some(err),
        });
    }

    let handoff = write_volatile_handoff(backend, target, ctx, HandoffSource::BootNext);

    Ok(BootNextOutcome {
        boot_num,
        slot_kind,
        handoff,
        full_device_path,
    })
}

/// Executes the complete **BootNext Path** (ADR-0005): prepares `BootNext` (+ exclusive
/// Ephemeral Boot Slot if needed), writes volatile handoff metadata, disables the 5-minute
/// watchdog, and triggers a UEFI Warm Reset.
pub fn execute_bootnext<B: BootExecBackend>(
    backend: &mut B,
    target: &BootTarget,
    ctx: &BootExecContext,
) -> Result<BootNextOutcome, BootNextError> {
    let outcome = prepare_bootnext(backend, target, ctx)?;
    let _ = backend.disable_watchdog();
    backend
        .reset_system(ResetKind::Warm)
        .map_err(|err| BootNextError {
            message: format!(
                "BootNext=0x{:04X} configured, but UEFI warm reset failed: {}",
                outcome.boot_num, err.message
            ),
            backend_error: Some(err),
        })?;
    Ok(outcome)
}

/// Dispatches execution for `target` according to its persisted per-target [`BootMethod`] preference.
pub fn execute_target_with_preference<B: BootExecBackend, P: BootMethodPreferenceStore>(
    backend: &mut B,
    target: &BootTarget,
    ctx: &BootExecContext,
    prefs: &P,
) -> Result<BootExecutionOutcome, BootExecutionError> {
    match prefs.preferred_method(&target.id) {
        BootMethod::Chainload => execute_chainload(backend, target, ctx)
            .map(BootExecutionOutcome::Chainload)
            .map_err(BootExecutionError::Chainload),
        BootMethod::BootNext => execute_bootnext(backend, target, ctx)
            .map(BootExecutionOutcome::BootNext)
            .map_err(BootExecutionError::BootNext),
    }
}

/// One-click UI fallback action after a synchronous Chainload error: optionally remembers
/// [`BootMethod::BootNext`] for `target.id` and immediately executes **BootNext Path**.
pub fn fallback_to_bootnext_and_remember<B: BootExecBackend, P: BootMethodPreferenceStore>(
    backend: &mut B,
    target: &BootTarget,
    ctx: &BootExecContext,
    prefs: &mut P,
    remember: bool,
) -> Result<BootNextOutcome, BootNextError> {
    if remember {
        prefs
            .set_preferred_method(&target.id, BootMethod::BootNext)
            .map_err(|err| BootNextError {
                message: format!(
                    "Failed to persist BootNext preference for {}: {}",
                    target.label, err.message
                ),
                backend_error: Some(err),
            })?;
    }
    execute_bootnext(backend, target, ctx)
}

fn load_option_matches_target(
    opt: &EfiLoadOption,
    target: &BootTarget,
    full_device_path: &[u8],
) -> bool {
    if !opt.is_active_boot() {
        return false;
    }
    if target.partition.has_cloned_guid() {
        return !full_device_path.is_empty() && opt.file_path_list == full_device_path;
    }
    let (opt_uuid, opt_path) = extract_load_option_gpt_uuid_and_path(&opt.file_path_list);
    if let (Some(opt_guid), Some(target_guid), Some(raw_opt_path)) =
        (opt_uuid, target.partition.part_uuid, opt_path)
    {
        let facts = crate::discovery::inspect_device_path(&opt.file_path_list);
        return opt_guid == target_guid
            && facts.hard_drive.is_some_and(|hd| {
                Some(hd.partition_number) == target.partition.partition_number
                    && Some(hd.partition_start) == target.partition.partition_start
                    && Some(hd.partition_size) == target.partition.partition_size
            })
            && (facts.disk_prefix.is_empty()
                || facts.disk_prefix
                    == crate::discovery::inspect_device_path(&target.partition.device_path_bytes)
                        .disk_prefix)
            && canonical_uefi_path_key(&raw_opt_path) == target.canonical_path_key;
    }
    target.partition.part_uuid.is_none()
        && !full_device_path.is_empty()
        && opt.file_path_list.as_slice() == full_device_path
}

/// Structured error returned when rebooting into UEFI/BIOS Firmware Setup UI fails.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FirmwareUiError {
    /// Firmware does not advertise `EFI_OS_INDICATIONS_BOOT_TO_FW_UI` (bit 0).
    Unsupported,
    /// Reading or updating `OsIndications` / issuing reset failed.
    Backend(BackendError),
}

/// Checks whether firmware advertises `EFI_OS_INDICATIONS_BOOT_TO_FW_UI` in `OsIndicationsSupported`.
pub fn supports_reboot_to_firmware_ui<B: BootExecBackend>(
    backend: &mut B,
) -> Result<bool, BackendError> {
    let Some((raw, _)) =
        backend.get_variable(EFI_GLOBAL_VARIABLE_GUID, VAR_OS_INDICATIONS_SUPPORTED)?
    else {
        return Ok(false);
    };
    let Ok(bits) = decode_u64_le(&raw) else {
        return Ok(false);
    };
    Ok(os_indications_supports_boot_to_fw_ui(bits))
}

/// Sets bit 0 (`EFI_OS_INDICATIONS_BOOT_TO_FW_UI`) in `OsIndications` (preserving any other bits)
/// and triggers a UEFI Warm Reset to enter BIOS/UEFI Firmware Setup.
pub fn reboot_to_firmware_ui<B: BootExecBackend>(backend: &mut B) -> Result<(), FirmwareUiError> {
    let supported = supports_reboot_to_firmware_ui(backend).map_err(FirmwareUiError::Backend)?;
    if !supported {
        return Err(FirmwareUiError::Unsupported);
    }

    let existing = match backend
        .get_variable(EFI_GLOBAL_VARIABLE_GUID, VAR_OS_INDICATIONS)
        .map_err(FirmwareUiError::Backend)?
    {
        Some((raw, _)) => decode_u64_le(&raw).unwrap_or(0),
        None => 0,
    };

    let updated = os_indications_with_boot_to_fw_ui(existing);
    let encoded = encode_u64_le(updated);
    backend
        .set_variable(
            EFI_GLOBAL_VARIABLE_GUID,
            VAR_OS_INDICATIONS,
            EFI_VARIABLE_NV_BS_RT,
            &encoded,
        )
        .map_err(FirmwareUiError::Backend)?;

    let _ = backend.disable_watchdog();
    backend
        .reset_system(ResetKind::Warm)
        .map_err(FirmwareUiError::Backend)
}
