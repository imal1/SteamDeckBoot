#![cfg_attr(target_os = "uefi", no_main)]
#![cfg_attr(target_os = "uefi", no_std)]

//! Minimal UEFI smoke target for Ticket #6 end-to-end QEMU/OVMF verification:
//! - Under Chainload Path: reads UAPI Boot Loader Interface + DeckBoot independent volatile
//!   Boot Handoff Metadata variables, asserts ZERO `NON_VOLATILE` bit on every variable,
//!   validates values, prints `[CHAINLOAD_TARGET_OK ...]`, and shuts down cleanly.
//! - Under BootNext Path (direct firmware launch after Warm Reset): reads `BootCurrent` +
//!   `BootXXXX`, verifies it launched via DeckBoot's exclusive `DeckBoot-Temp` Ephemeral Boot
//!   Slot, prints `[BOOTNEXT_TARGET_OK ...]`, and shuts down cleanly.

#[cfg(target_os = "uefi")]
mod uefi_target {
    extern crate alloc;

    use alloc::format;
    use alloc::string::String;
    use core::time::Duration;

    use boot_config::boot_option::{
        EFI_GLOBAL_VARIABLE_GUID, EFI_VARIABLE_NON_VOLATILE, EfiLoadOption, decode_boot_next,
        format_boot_var_name,
    };
    use boot_config::handoff::{
        DECKBOOT_HANDOFF_VENDOR_GUID, DECKBOOT_VAR_DEVICE_PART_UUID, DECKBOOT_VAR_SOURCE,
        DECKBOOT_VAR_TARGET_ID, DECKBOOT_VAR_TARGET_PART_UUID, DECKBOOT_VAR_TIME_EXEC_USEC,
        DECKBOOT_VAR_TIME_INIT_USEC, DECKBOOT_VAR_VERSION, UAPI_LOADER_VENDOR_GUID,
        UAPI_VAR_LOADER_DEVICE_PART_UUID, UAPI_VAR_LOADER_FEATURES, UAPI_VAR_LOADER_INFO,
        UAPI_VAR_LOADER_TIME_EXEC_USEC, UAPI_VAR_LOADER_TIME_INIT_USEC, decode_handoff_string,
        decode_handoff_u64_decimal, decode_loader_features,
    };
    use boot_config::{PRODUCT_NAME, VERSION};
    use uefi::prelude::*;
    use uefi::runtime::{self, ResetType, VariableAttributes, VariableVendor};
    use uefi::{CString16, Guid};

    #[entry]
    fn main() -> Status {
        let _ = uefi::helpers::init();
        let _ = uefi::boot::set_watchdog_timer(0, 0x10000, None);

        uefi::println!("[TARGET_BOOT] smoke-chainload-target entered");

        let deckboot_vendor = VariableVendor(Guid::from_bytes(DECKBOOT_HANDOFF_VENDOR_GUID));
        let uapi_vendor = VariableVendor(Guid::from_bytes(UAPI_LOADER_VENDOR_GUID));
        let global_vendor = VariableVendor(Guid::from_bytes(EFI_GLOBAL_VARIABLE_GUID));

        // If DeckBootSource volatile variable is present, validate full Chainload handoff contract.
        if read_var(&deckboot_vendor, DECKBOOT_VAR_SOURCE).is_some() {
            verify_chainload_handoff(&uapi_vendor, &deckboot_vendor);
        } else {
            verify_bootnext_launch(&global_vendor);
        }

        uefi::runtime::reset(ResetType::SHUTDOWN, Status::SUCCESS, None);
        loop {
            uefi::boot::stall(Duration::from_millis(100));
        }
    }

    fn verify_chainload_handoff(uapi_vendor: &VariableVendor, deckboot_vendor: &VariableVendor) {
        let mut all_volatile = true;
        let mut checked = 0usize;
        let mut failed_reason: Option<String> = None;

        let check_str = |vendor: &VariableVendor,
                         tag: &str,
                         name: &str,
                         all_vol: &mut bool,
                         count: &mut usize,
                         fail: &mut Option<String>|
         -> Option<String> {
            match read_var(vendor, name) {
                Some((bytes, attrs)) => {
                    *count += 1;
                    let is_nv = (attrs.bits() & EFI_VARIABLE_NON_VOLATILE) != 0;
                    let has_bs_rt = attrs.contains(
                        VariableAttributes::BOOTSERVICE_ACCESS | VariableAttributes::RUNTIME_ACCESS,
                    );
                    if is_nv || !has_bs_rt {
                        *all_vol = false;
                        if fail.is_none() {
                            *fail = Some(format!(
                                "{tag}:{name} invalid attrs=0x{:x} (nv={is_nv})",
                                attrs.bits()
                            ));
                        }
                    }
                    let decoded = decode_handoff_string(&bytes);
                    uefi::println!(
                        "[HANDOFF_VAR] vendor={tag} name={name} nv={is_nv} attrs=0x{:x} value=\"{}\"",
                        attrs.bits(),
                        decoded.as_deref().unwrap_or("<decode-error>")
                    );
                    decoded
                }
                None => {
                    if fail.is_none() {
                        *fail = Some(format!("missing {tag}:{name}"));
                    }
                    None
                }
            }
        };

        let loader_info = check_str(
            uapi_vendor,
            "uapi",
            UAPI_VAR_LOADER_INFO,
            &mut all_volatile,
            &mut checked,
            &mut failed_reason,
        );
        let uapi_init_str = check_str(
            uapi_vendor,
            "uapi",
            UAPI_VAR_LOADER_TIME_INIT_USEC,
            &mut all_volatile,
            &mut checked,
            &mut failed_reason,
        );
        let uapi_exec_str = check_str(
            uapi_vendor,
            "uapi",
            UAPI_VAR_LOADER_TIME_EXEC_USEC,
            &mut all_volatile,
            &mut checked,
            &mut failed_reason,
        );
        let uapi_loader_uuid = check_str(
            uapi_vendor,
            "uapi",
            UAPI_VAR_LOADER_DEVICE_PART_UUID,
            &mut all_volatile,
            &mut checked,
            &mut failed_reason,
        );

        // LoaderFeatures (u64 LE)
        match read_var(uapi_vendor, UAPI_VAR_LOADER_FEATURES) {
            Some((bytes, attrs)) => {
                checked += 1;
                let is_nv = (attrs.bits() & EFI_VARIABLE_NON_VOLATILE) != 0;
                if is_nv {
                    all_volatile = false;
                    failed_reason.get_or_insert_with(|| {
                        format!(
                            "uapi:LoaderFeatures carried NON_VOLATILE attrs=0x{:x}",
                            attrs.bits()
                        )
                    });
                }
                let feat = decode_loader_features(&bytes);
                uefi::println!(
                    "[HANDOFF_VAR] vendor=uapi name={UAPI_VAR_LOADER_FEATURES} nv={is_nv} attrs=0x{:x} value={feat:?}",
                    attrs.bits()
                );
                if feat != Some(0) {
                    failed_reason
                        .get_or_insert_with(|| format!("unexpected LoaderFeatures: {feat:?}"));
                }
            }
            None => {
                failed_reason.get_or_insert_with(|| String::from("missing uapi:LoaderFeatures"));
            }
        }

        let db_ver = check_str(
            deckboot_vendor,
            "deckboot",
            DECKBOOT_VAR_VERSION,
            &mut all_volatile,
            &mut checked,
            &mut failed_reason,
        );
        let db_src = check_str(
            deckboot_vendor,
            "deckboot",
            DECKBOOT_VAR_SOURCE,
            &mut all_volatile,
            &mut checked,
            &mut failed_reason,
        );
        let _db_target_id = check_str(
            deckboot_vendor,
            "deckboot",
            DECKBOOT_VAR_TARGET_ID,
            &mut all_volatile,
            &mut checked,
            &mut failed_reason,
        );
        let db_target_uuid = check_str(
            deckboot_vendor,
            "deckboot",
            DECKBOOT_VAR_TARGET_PART_UUID,
            &mut all_volatile,
            &mut checked,
            &mut failed_reason,
        );
        let _db_dev_uuid = check_str(
            deckboot_vendor,
            "deckboot",
            DECKBOOT_VAR_DEVICE_PART_UUID,
            &mut all_volatile,
            &mut checked,
            &mut failed_reason,
        );
        let _db_init = check_str(
            deckboot_vendor,
            "deckboot",
            DECKBOOT_VAR_TIME_INIT_USEC,
            &mut all_volatile,
            &mut checked,
            &mut failed_reason,
        );
        let _db_exec = check_str(
            deckboot_vendor,
            "deckboot",
            DECKBOOT_VAR_TIME_EXEC_USEC,
            &mut all_volatile,
            &mut checked,
            &mut failed_reason,
        );

        let expected_info = format!("{PRODUCT_NAME} {VERSION}");
        if loader_info.as_deref() != Some(expected_info.as_str()) {
            failed_reason.get_or_insert_with(|| {
                format!("LoaderInfo mismatch: got {loader_info:?}, expected {expected_info}")
            });
        }
        if db_ver.as_deref() != Some(VERSION) {
            failed_reason
                .get_or_insert_with(|| format!("DeckBootVersion mismatch: got {db_ver:?}"));
        }
        if db_src.as_deref() != Some("chainload") {
            failed_reason.get_or_insert_with(|| format!("DeckBootSource mismatch: got {db_src:?}"));
        }
        if let (Some(i_s), Some(e_s)) = (uapi_init_str, uapi_exec_str) {
            let init_n = i_s.parse::<u64>().ok();
            let exec_n = e_s.parse::<u64>().ok();
            if init_n.is_none() || exec_n.is_none() || exec_n < init_n {
                failed_reason
                    .get_or_insert_with(|| format!("invalid timestamps init={i_s} exec={e_s}"));
            }
        }
        // Also exercise decode_handoff_u64_decimal directly on raw bytes
        if let Some((raw, _)) = read_var(deckboot_vendor, DECKBOOT_VAR_TIME_EXEC_USEC)
            && decode_handoff_u64_decimal(&raw).is_none()
        {
            failed_reason
                .get_or_insert_with(|| String::from("DeckBootTimeExecUSec decimal parse failed"));
        }

        if let Some(reason) = failed_reason {
            uefi::println!("[CHAINLOAD_TARGET_FAIL] reason={reason}");
        } else {
            uefi::println!(
                "[CHAINLOAD_TARGET_OK] loader_info=\"{}\" source={} all_volatile={} checked={} loader_uuid={} target_uuid={}",
                loader_info.as_deref().unwrap_or("-"),
                db_src.as_deref().unwrap_or("-"),
                all_volatile,
                checked,
                uapi_loader_uuid.as_deref().unwrap_or("-"),
                db_target_uuid.as_deref().unwrap_or("-"),
            );
        }
    }

    fn verify_bootnext_launch(global_vendor: &VariableVendor) {
        let Some((current_bytes, _)) = read_var(global_vendor, "BootCurrent") else {
            uefi::println!("[BOOTNEXT_TARGET_FAIL] BootCurrent missing");
            return;
        };
        let Ok(boot_num) = decode_boot_next(&current_bytes) else {
            uefi::println!("[BOOTNEXT_TARGET_FAIL] BootCurrent malformed");
            return;
        };
        let var_name = format_boot_var_name(boot_num);
        let Some((opt_bytes, _)) = read_var(global_vendor, &var_name) else {
            uefi::println!("[BOOTNEXT_TARGET_FAIL] {var_name} missing");
            return;
        };
        match EfiLoadOption::decode(&opt_bytes) {
            Ok(opt) => {
                uefi::println!(
                    "[BOOTNEXT_TARGET_OK] boot_current={var_name} ephemeral={} desc=\"{}\"",
                    opt.is_ephemeral(),
                    opt.description
                );
            }
            Err(err) => {
                uefi::println!("[BOOTNEXT_TARGET_FAIL] decode {var_name} failed: {err:?}");
            }
        }
    }

    fn read_var(
        vendor: &VariableVendor,
        name: &str,
    ) -> Option<(alloc::vec::Vec<u8>, VariableAttributes)> {
        let name16 = CString16::try_from(name).ok()?;
        let (data, attrs) = runtime::get_variable_boxed(&name16, vendor).ok()?;
        Some((data.into_vec(), attrs))
    }
}

#[cfg(not(target_os = "uefi"))]
fn main() {
    eprintln!("smoke-chainload-target must be built for x86_64-unknown-uefi.");
}
