//! Live UEFI firmware backend implementing [`BootExecBackend`] over safe `uefi 0.42.0`
//! Boot Services and Runtime Services APIs.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use uefi::boot::{self, LoadImageSource};
use uefi::proto::BootPolicy;
use uefi::proto::device_path::{DevicePath, build};
use uefi::runtime::{self, ResetType, VariableAttributes, VariableVendor};
use uefi::{CString16, Guid, Handle, Status};

use crate::boot_exec::{
    BackendError, BackendErrorKind, BootExecBackend, BootExecContext, EphemeralCleanupReport,
    ResetKind, cleanup_ephemeral_boot_slots,
};
use crate::discovery::{format_uefi_guid, inspect_device_path, normalize_uefi_path};
use crate::uefi_discovery::current_self_image_identity;

/// Live UEFI [`BootExecBackend`] using `uefi::boot` and `uefi::runtime` services.
pub struct UefiBootExecBackend {
    start_tsc: u64,
    ticks_per_usec: u64,
    fallback_usec: u64,
    loader_device_part_uuid: Option<String>,
}

impl UefiBootExecBackend {
    /// Initializes the live UEFI execution backend, calibrating a lightweight microsecond
    /// monotonic timer and capturing the Host ESP GPT partition UUID from `LoadedImage`.
    #[must_use]
    pub fn new() -> Self {
        let (start_tsc, ticks_per_usec) = calibrate_tsc();
        let loader_device_part_uuid = resolve_loader_device_part_uuid();
        Self {
            start_tsc,
            ticks_per_usec,
            fallback_usec: 0,
            loader_device_part_uuid,
        }
    }
}

impl Default for UefiBootExecBackend {
    fn default() -> Self {
        Self::new()
    }
}

/// Convenience startup sequence for the Boot Manager (`#6`/`#7`/`#8`):
/// 1. Initializes [`UefiBootExecBackend`];
/// 2. Disables the 5-minute UEFI firmware watchdog;
/// 3. Captures `time_init_usec` in [`BootExecContext`];
/// 4. Cleans up any leftover DeckBoot exclusive Ephemeral Boot Slots (`DeckBoot-Temp`).
#[must_use]
pub fn init_uefi_boot_session(
    version: &str,
) -> (UefiBootExecBackend, BootExecContext, EphemeralCleanupReport) {
    let mut backend = UefiBootExecBackend::new();
    let _ = backend.disable_watchdog();
    // BLI timestamps share the firmware clock origin. The calibration delay
    // is loader work, not the time spent in firmware before loader startup.
    let time_init_usec = backend
        .start_tsc
        .checked_div(backend.ticks_per_usec)
        .unwrap_or(0);
    let cleanup = cleanup_ephemeral_boot_slots(&mut backend);
    let ctx = BootExecContext::new(version, time_init_usec);
    (backend, ctx, cleanup)
}

impl BootExecBackend for UefiBootExecBackend {
    type ImageHandle = Handle;

    fn current_time_usec(&mut self) -> u64 {
        if let Some(computed) = read_tsc().checked_div(self.ticks_per_usec) {
            self.fallback_usec = self.fallback_usec.max(computed);
            self.fallback_usec
        } else {
            self.fallback_usec = self.fallback_usec.saturating_add(1);
            self.fallback_usec
        }
    }

    fn loader_device_part_uuid(&self) -> Option<String> {
        self.loader_device_part_uuid.clone()
    }

    fn disable_watchdog(&mut self) -> Result<(), BackendError> {
        boot::set_watchdog_timer(0, 0x10000, None)
            .map_err(|err| map_uefi_err("SetWatchdogTimer(0)", err))
    }

    fn build_target_device_path(
        &mut self,
        partition_device_path: &[u8],
        uefi_file_path: &str,
    ) -> Result<Vec<u8>, BackendError> {
        let part_dp = <&DevicePath>::try_from(partition_device_path).map_err(|err| {
            BackendError::new(
                BackendErrorKind::InvalidParameter,
                format!("invalid partition DevicePath bytes: {err:?}"),
            )
        })?;
        let normalized = normalize_uefi_path(uefi_file_path);
        let file_path16 = CString16::try_from(normalized.as_str()).map_err(|_| {
            BackendError::new(
                BackendErrorKind::InvalidParameter,
                format!("invalid UCS-2 UEFI file path: {normalized}"),
            )
        })?;

        let mut buf = Vec::new();
        let mut builder = build::DevicePathBuilder::with_vec(&mut buf);
        for node in part_dp.node_iter() {
            builder = builder.push(&node).map_err(|err| {
                BackendError::new(
                    BackendErrorKind::InvalidParameter,
                    format!("DevicePathBuilder::push(partition node) failed: {err:?}"),
                )
            })?;
        }
        let full_dp = builder
            .push(&build::media::FilePath {
                path_name: &file_path16,
            })
            .map_err(|err| {
                BackendError::new(
                    BackendErrorKind::InvalidParameter,
                    format!("DevicePathBuilder::push(FilePath) failed: {err:?}"),
                )
            })?
            .finalize()
            .map_err(|err| {
                BackendError::new(
                    BackendErrorKind::InvalidParameter,
                    format!("DevicePathBuilder::finalize failed: {err:?}"),
                )
            })?;

        Ok(full_dp.as_bytes().to_vec())
    }

    fn get_variable(
        &mut self,
        vendor_guid: [u8; 16],
        name: &str,
    ) -> Result<Option<(Vec<u8>, u32)>, BackendError> {
        let name16 = to_var_name16(name)?;
        let vendor = VariableVendor(Guid::from_bytes(vendor_guid));
        match runtime::get_variable_boxed(&name16, &vendor) {
            Ok((data, attrs)) => Ok(Some((data.into_vec(), attrs.bits()))),
            Err(err) if err.status() == Status::NOT_FOUND => Ok(None),
            Err(err) => Err(map_uefi_err("GetVariable", err)),
        }
    }

    fn set_variable(
        &mut self,
        vendor_guid: [u8; 16],
        name: &str,
        attributes: u32,
        data: &[u8],
    ) -> Result<(), BackendError> {
        let name16 = to_var_name16(name)?;
        let vendor = VariableVendor(Guid::from_bytes(vendor_guid));
        let attrs = VariableAttributes::from_bits_truncate(attributes);
        runtime::set_variable(&name16, &vendor, attrs, data)
            .map_err(|err| map_uefi_err("SetVariable", err))
    }

    fn delete_variable(&mut self, vendor_guid: [u8; 16], name: &str) -> Result<(), BackendError> {
        let name16 = to_var_name16(name)?;
        let vendor = VariableVendor(Guid::from_bytes(vendor_guid));
        match runtime::delete_variable(&name16, &vendor) {
            Ok(()) => Ok(()),
            Err(err) if err.status() == Status::NOT_FOUND => Ok(()),
            Err(err) => Err(map_uefi_err("DeleteVariable", err)),
        }
    }

    fn list_variable_names(&mut self, vendor_guid: [u8; 16]) -> Result<Vec<String>, BackendError> {
        let target_vendor = VariableVendor(Guid::from_bytes(vendor_guid));
        let mut names = Vec::new();
        for key_res in runtime::variable_keys() {
            match key_res {
                Ok(key) if key.vendor == target_vendor => {
                    names.push(key.name.to_string());
                }
                Ok(_) => {}
                Err(err) => return Err(map_uefi_err("GetNextVariableName", err)),
            }
        }
        Ok(names)
    }

    fn load_image_from_device_path(
        &mut self,
        device_path: &[u8],
    ) -> Result<Self::ImageHandle, BackendError> {
        let dp = <&DevicePath>::try_from(device_path).map_err(|err| {
            BackendError::new(
                BackendErrorKind::InvalidParameter,
                format!("invalid full DevicePath bytes for LoadImage: {err:?}"),
            )
        })?;
        boot::load_image(
            boot::image_handle(),
            LoadImageSource::FromDevicePath {
                device_path: dp,
                boot_policy: BootPolicy::BootSelection,
            },
        )
        .map_err(|err| map_uefi_err("LoadImage(FromDevicePath)", err))
    }

    fn start_image(&mut self, handle: Self::ImageHandle) -> Result<(), BackendError> {
        boot::start_image(handle).map_err(|err| map_uefi_err("StartImage", err))
    }

    fn unload_image(&mut self, handle: Self::ImageHandle) -> Result<(), BackendError> {
        boot::unload_image(handle).map_err(|err| map_uefi_err("UnloadImage", err))
    }

    fn reset_system(&mut self, kind: ResetKind) -> Result<(), BackendError> {
        let reset_type = match kind {
            ResetKind::Warm => ResetType::WARM,
            ResetKind::Cold => ResetType::COLD,
            ResetKind::Shutdown => ResetType::SHUTDOWN,
        };
        // `uefi 0.42.0` `runtime::reset` returns `()`, so spin safely until firmware resets.
        runtime::reset(reset_type, Status::SUCCESS, None);
        loop {
            core::hint::spin_loop();
        }
    }
}

fn resolve_loader_device_part_uuid() -> Option<String> {
    let self_id = current_self_image_identity()?;
    let uuid_bytes = self_id.part_uuid.or_else(|| {
        inspect_device_path(&self_id.device_path_bytes)
            .hard_drive
            .and_then(|hd| hd.gpt_part_uuid)
    })?;
    Some(format_uefi_guid(&uuid_bytes))
}

fn calibrate_tsc() -> (u64, u64) {
    let t0 = read_tsc();
    boot::stall(Duration::from_millis(2));
    let t1 = read_tsc();
    let delta = t1.saturating_sub(t0);
    let ticks_per_usec = delta / 2_000;
    (t0, ticks_per_usec)
}

#[cfg(target_arch = "x86_64")]
fn read_tsc() -> u64 {
    // SAFETY: `RDTSC` is part of the baseline x86-64 ISA and read-only.
    unsafe { core::arch::x86_64::_rdtsc() }
}

#[cfg(not(target_arch = "x86_64"))]
fn read_tsc() -> u64 {
    0
}

fn to_var_name16(name: &str) -> Result<CString16, BackendError> {
    CString16::try_from(name).map_err(|_| {
        BackendError::new(
            BackendErrorKind::InvalidParameter,
            format!("invalid UCS-2 UEFI variable name: {name}"),
        )
    })
}

fn map_uefi_err(op: &str, err: uefi::Error) -> BackendError {
    let status = err.status();
    let kind = match status {
        Status::NOT_FOUND => BackendErrorKind::NotFound,
        Status::UNSUPPORTED => BackendErrorKind::Unsupported,
        Status::INVALID_PARAMETER => BackendErrorKind::InvalidParameter,
        Status::ACCESS_DENIED => BackendErrorKind::AccessDenied,
        Status::LOAD_ERROR => BackendErrorKind::LoadError,
        Status::SECURITY_VIOLATION => BackendErrorKind::SecurityViolation,
        Status::OUT_OF_RESOURCES => BackendErrorKind::OutOfResources,
        Status::DEVICE_ERROR => BackendErrorKind::DeviceError,
        other => BackendErrorKind::FirmwareStatus(other.0),
    };
    BackendError::new(kind, format!("{op} failed with {status:?}"))
}

/// End-to-end QEMU/OVMF verification harness gated strictly under `--features smoke-chainload`.
#[cfg(feature = "smoke-chainload")]
pub fn run_smoke_chainload(version: &str) -> ! {
    use boot_config::boot_option::{
        EFI_GLOBAL_VARIABLE_GUID, decode_boot_order, format_boot_var_name,
    };

    use crate::boot_exec::{
        BootNextSlotKind, ChainloadStage, execute_bootnext, execute_chainload, prepare_bootnext,
        supports_reboot_to_firmware_ui,
    };
    use crate::discovery::{MediaKind, ScanMode};
    use crate::uefi_discovery::discover_uefi_targets;

    let (mut backend, ctx, startup_cleanup) = init_uefi_boot_session(version);
    uefi::println!(
        "[SMOKE_CLEANUP_INIT] removed={} cleared_boot_next={} warnings={}",
        startup_cleanup.removed_slots.len(),
        startup_cleanup.cleared_boot_next,
        startup_cleanup.warnings.len(),
    );

    // Multi-boot Scenario B (Boot 3): if startup cleanup found & deleted a leftover ephemeral
    // slot from the prior BootNext run, verify BootOrder is clean and shut down.
    if !startup_cleanup.removed_slots.is_empty() {
        let removed_names: Vec<String> = startup_cleanup
            .removed_slots
            .iter()
            .map(|&s| format_boot_var_name(s))
            .collect();
        let boot_order_clean = match backend.get_variable(EFI_GLOBAL_VARIABLE_GUID, "BootOrder") {
            Ok(Some((raw, _))) => decode_boot_order(&raw)
                .map(|order| {
                    startup_cleanup
                        .removed_slots
                        .iter()
                        .all(|s| !order.contains(s))
                })
                .unwrap_or(false),
            _ => true,
        };
        uefi::println!(
            "[EPHEMERAL_REENTRY_CLEANUP_OK] removed={} boot_order_clean={}",
            removed_names.join(","),
            boot_order_clean
        );
        let _ = backend.reset_system(ResetKind::Shutdown);
        loop {
            core::hint::spin_loop();
        }
    }

    let fw_ui_supported = supports_reboot_to_firmware_ui(&mut backend).unwrap_or(false);
    uefi::println!("[SMOKE_OS_INDICATIONS] supported={fw_ui_supported}");

    let report = discover_uefi_targets(ScanMode::Deep);
    uefi::println!("[SMOKE_TARGETS] count={} mode=deep", report.targets.len());

    // Scenario A: Internal ESP contains \EFI\Test\grubx64.efi ->
    // verify ephemeral single-slot reuse+cleanup, synchronous chainload error recovery,
    // and live Chainload Path with volatile handoff inspection inside test-target.efi.
    if let Some(chainload_target) = report
        .targets
        .iter()
        .find(|t| t.canonical_path_key == "\\EFI\\TEST\\GRUBX64.EFI")
    {
        // 1. Ephemeral slot allocation, single-slot reuse, and startup cleanup cycle
        let mut fake_ext_a = chainload_target.clone();
        fake_ext_a.file_path = String::from("\\EFI\\deckboot\\ephemeral-probe-a.efi");
        fake_ext_a.canonical_path_key = String::from("\\EFI\\DECKBOOT\\EPHEMERAL-PROBE-A.EFI");
        let mut fake_ext_b = chainload_target.clone();
        fake_ext_b.file_path = String::from("\\EFI\\deckboot\\ephemeral-probe-b.efi");
        fake_ext_b.canonical_path_key = String::from("\\EFI\\DECKBOOT\\EPHEMERAL-PROBE-B.EFI");

        let first = prepare_bootnext(&mut backend, &fake_ext_a, &ctx)
            .expect("first prepare_bootnext must succeed");
        let second = prepare_bootnext(&mut backend, &fake_ext_b, &ctx)
            .expect("second prepare_bootnext must reuse single ephemeral slot");
        let reused_same_slot = matches!(
            (first.slot_kind, second.slot_kind),
            (
                BootNextSlotKind::EphemeralSlot {
                    slot: s1,
                    reused_existing: false,
                },
                BootNextSlotKind::EphemeralSlot {
                    slot: s2,
                    reused_existing: true,
                }
            ) if s1 == s2
        );
        let order_untouched = match backend.get_variable(EFI_GLOBAL_VARIABLE_GUID, "BootOrder") {
            Ok(Some((raw, _))) => decode_boot_order(&raw)
                .map(|order| !order.contains(&first.boot_num))
                .unwrap_or(false),
            _ => true,
        };
        let cleaned = cleanup_ephemeral_boot_slots(&mut backend);
        uefi::println!(
            "[SMOKE_EPHEMERAL_CYCLE_OK] slot={} reused_single={} boot_order_untouched={} cleaned={} cleared_boot_next={}",
            format_boot_var_name(first.boot_num),
            reused_same_slot,
            order_untouched,
            cleaned.removed_slots == alloc::vec![first.boot_num],
            cleaned.cleared_boot_next,
        );

        // 2. Synchronous Chainload error recovery (non-existent image must NOT hang/panic)
        let mut missing_target = chainload_target.clone();
        missing_target.label = String::from("Missing Test Target");
        missing_target.file_path = String::from("\\EFI\\Linux\\does-not-exist.efi");
        missing_target.canonical_path_key = String::from("\\EFI\\LINUX\\DOES-NOT-EXIST.EFI");
        match execute_chainload(&mut backend, &missing_target, &ctx) {
            Err(err) => {
                uefi::println!(
                    "[CHAINLOAD_ERR_RECOVERED] stage={} can_fallback={} msg=\"{}\"",
                    match err.stage {
                        ChainloadStage::BuildDevicePath => "BuildDevicePath",
                        ChainloadStage::LoadImage => "LoadImage",
                        ChainloadStage::StartImage => "StartImage",
                    },
                    err.can_fallback_to_bootnext,
                    err.message,
                );
            }
            Ok(_) => {
                uefi::println!("[CHAINLOAD_ERR_FAIL] missing target unexpectedly succeeded");
            }
        }

        // 3. Live Chainload Path into \EFI\Test\grubx64.efi
        uefi::println!(
            "[SMOKE_CHAINLOAD_LAUNCH] target={} path={}",
            chainload_target.id,
            chainload_target.file_path
        );
        match execute_chainload(&mut backend, chainload_target, &ctx) {
            Ok(_) => {
                uefi::println!("[SMOKE_CHAINLOAD_RETURNED]");
            }
            Err(err) => {
                uefi::println!("[SMOKE_CHAINLOAD_FAIL] {}", err.message);
            }
        }
        let _ = backend.reset_system(ResetKind::Shutdown);
        loop {
            core::hint::spin_loop();
        }
    }

    // Scenario B (Boot 1): External USB target with NO pre-existing firmware BootXXXX entry ->
    // allocate single exclusive DeckBoot-Temp ephemeral slot, set BootNext, and warm reset!
    if let Some(ext_target) = report
        .targets
        .iter()
        .find(|t| t.media == MediaKind::External)
    {
        uefi::println!(
            "[SMOKE_BOOTNEXT_LAUNCH] target={} path={}",
            ext_target.id,
            ext_target.file_path
        );
        match prepare_bootnext(&mut backend, ext_target, &ctx) {
            Ok(outcome) => {
                uefi::println!(
                    "[SMOKE_BOOTNEXT_PREPARED] boot_num={} slot_kind={:?}",
                    format_boot_var_name(outcome.boot_num),
                    outcome.slot_kind
                );
                // Re-run via execute_bootnext (which reuses the same single ephemeral slot & warm-resets)
                if let Err(err) = execute_bootnext(&mut backend, ext_target, &ctx) {
                    uefi::println!("[SMOKE_BOOTNEXT_FAIL] {}", err.message);
                }
            }
            Err(err) => {
                uefi::println!("[SMOKE_BOOTNEXT_FAIL] {}", err.message);
            }
        }
    } else {
        uefi::println!(
            "[SMOKE_CHAINLOAD_FAIL] no test-target.efi or external USB target discovered"
        );
    }

    let _ = backend.reset_system(ResetKind::Shutdown);
    loop {
        core::hint::spin_loop();
    }
}
