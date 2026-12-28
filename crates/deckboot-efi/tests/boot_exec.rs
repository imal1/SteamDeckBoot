use std::collections::BTreeMap;

use boot_config::boot_option::{
    EFI_GLOBAL_VARIABLE_GUID, EFI_VARIABLE_NON_VOLATILE, EFI_VARIABLE_NV_BS_RT, EfiLoadOption,
    append_file_path_node_bytes, decode_boot_next, decode_boot_order, encode_boot_next,
    encode_boot_order, format_boot_var_name,
};
use deckboot_efi::boot_exec::{
    BackendError, BackendErrorKind, BootExecBackend, ResetKind, cleanup_ephemeral_boot_slots,
};

#[derive(Default)]
struct FakeBootExecBackend {
    vars: BTreeMap<([u8; 16], String), (Vec<u8>, u32)>,
    set_log: Vec<([u8; 16], String, u32)>,
    nv_write_count: usize,
    clock_usec: u64,
    loader_part_uuid: Option<String>,
    watchdog_disabled: bool,
    loaded_device_paths: Vec<Vec<u8>>,
    next_handle: usize,
    started_handles: Vec<usize>,
    unloaded_handles: Vec<usize>,
    load_error: Option<BackendError>,
    start_error: Option<BackendError>,
    fail_read: Option<&'static str>,
    fail_write: Option<&'static str>,
    fail_delete: Option<&'static str>,
    resets: Vec<ResetKind>,
}

impl FakeBootExecBackend {
    fn seed_var(&mut self, vendor: [u8; 16], name: &str, attrs: u32, data: Vec<u8>) {
        self.vars
            .insert((vendor, String::from(name)), (data, attrs));
    }

    fn get_var_raw(&self, vendor: [u8; 16], name: &str) -> Option<&(Vec<u8>, u32)> {
        self.vars.get(&(vendor, String::from(name)))
    }
}

impl BootExecBackend for FakeBootExecBackend {
    type ImageHandle = usize;

    fn current_time_usec(&mut self) -> u64 {
        self.clock_usec += 1_000;
        self.clock_usec
    }

    fn loader_device_part_uuid(&self) -> Option<String> {
        self.loader_part_uuid.clone()
    }

    fn disable_watchdog(&mut self) -> Result<(), BackendError> {
        self.watchdog_disabled = true;
        Ok(())
    }

    fn build_target_device_path(
        &mut self,
        partition_device_path: &[u8],
        uefi_file_path: &str,
    ) -> Result<Vec<u8>, BackendError> {
        append_file_path_node_bytes(partition_device_path, uefi_file_path).map_err(|err| {
            BackendError::new(
                BackendErrorKind::InvalidParameter,
                format!("invalid device path: {err:?}"),
            )
        })
    }

    fn get_variable(
        &mut self,
        vendor_guid: [u8; 16],
        name: &str,
    ) -> Result<Option<(Vec<u8>, u32)>, BackendError> {
        if self.fail_read == Some(name) {
            return Err(BackendError::new(
                BackendErrorKind::DeviceError,
                "simulated firmware read failure",
            ));
        }
        Ok(self.vars.get(&(vendor_guid, String::from(name))).cloned())
    }

    fn set_variable(
        &mut self,
        vendor_guid: [u8; 16],
        name: &str,
        attributes: u32,
        data: &[u8],
    ) -> Result<(), BackendError> {
        if self.fail_write == Some(name) {
            return Err(BackendError::new(
                BackendErrorKind::DeviceError,
                "simulated firmware write failure",
            ));
        }
        if (attributes & EFI_VARIABLE_NON_VOLATILE) != 0 {
            self.nv_write_count += 1;
        }
        self.set_log
            .push((vendor_guid, String::from(name), attributes));
        self.vars.insert(
            (vendor_guid, String::from(name)),
            (data.to_vec(), attributes),
        );
        Ok(())
    }

    fn delete_variable(&mut self, vendor_guid: [u8; 16], name: &str) -> Result<(), BackendError> {
        if self.fail_delete == Some(name) {
            return Err(BackendError::new(
                BackendErrorKind::DeviceError,
                "simulated firmware delete failure",
            ));
        }
        self.vars.remove(&(vendor_guid, String::from(name)));
        Ok(())
    }

    fn list_variable_names(&mut self, vendor_guid: [u8; 16]) -> Result<Vec<String>, BackendError> {
        Ok(self
            .vars
            .keys()
            .filter(|(g, _)| *g == vendor_guid)
            .map(|(_, name)| name.clone())
            .collect())
    }

    fn load_image_from_device_path(
        &mut self,
        device_path: &[u8],
    ) -> Result<Self::ImageHandle, BackendError> {
        self.loaded_device_paths.push(device_path.to_vec());
        if let Some(err) = self.load_error.clone() {
            return Err(err);
        }
        self.next_handle += 1;
        Ok(self.next_handle)
    }

    fn start_image(&mut self, handle: Self::ImageHandle) -> Result<(), BackendError> {
        self.started_handles.push(handle);
        if let Some(err) = self.start_error.clone() {
            return Err(err);
        }
        Ok(())
    }

    fn unload_image(&mut self, handle: Self::ImageHandle) -> Result<(), BackendError> {
        self.unloaded_handles.push(handle);
        Ok(())
    }

    fn reset_system(&mut self, kind: ResetKind) -> Result<(), BackendError> {
        self.resets.push(kind);
        Ok(())
    }
}

fn end_entire_dp() -> Vec<u8> {
    vec![0x7F, 0xFF, 0x04, 0x00]
}

#[test]
fn startup_cleanup_deletes_only_deckboot_ephemeral_slots_and_preserves_os_and_insyde_entries() {
    let mut backend = FakeBootExecBackend::default();

    let steamos = EfiLoadOption::new_active("SteamOS", end_entire_dp(), Vec::new())
        .encode()
        .unwrap();
    let deckboot = EfiLoadOption::new_active("DeckBoot", end_entire_dp(), Vec::new())
        .encode()
        .unwrap();
    let insyde_usb = EfiLoadOption::new_active("EFI USB Device", end_entire_dp(), vec![0x52, 0x43])
        .encode()
        .unwrap();
    let impostor = EfiLoadOption::new_active("DeckBoot-Temp", end_entire_dp(), Vec::new())
        .encode()
        .unwrap();
    let ephemeral_80 = EfiLoadOption::new_ephemeral(end_entire_dp())
        .encode()
        .unwrap();
    let ephemeral_82 = EfiLoadOption::new_ephemeral(end_entire_dp())
        .encode()
        .unwrap();

    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot0001",
        EFI_VARIABLE_NV_BS_RT,
        steamos,
    );
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot0002",
        EFI_VARIABLE_NV_BS_RT,
        deckboot,
    );
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot0080",
        EFI_VARIABLE_NV_BS_RT,
        ephemeral_80,
    );
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot0081",
        EFI_VARIABLE_NV_BS_RT,
        impostor,
    );
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot0082",
        EFI_VARIABLE_NV_BS_RT,
        ephemeral_82,
    );
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot2001",
        EFI_VARIABLE_NV_BS_RT,
        insyde_usb,
    );
    // Corrupt non-ephemeral entry must not crash cleanup
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot0009",
        EFI_VARIABLE_NV_BS_RT,
        vec![0x01],
    );

    // BootNext points to leftover ephemeral slot 0x0080; BootOrder accidentally contains 0x0080
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "BootNext",
        EFI_VARIABLE_NV_BS_RT,
        encode_boot_next(0x0080).to_vec(),
    );
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "BootOrder",
        EFI_VARIABLE_NV_BS_RT,
        encode_boot_order(&[0x0002, 0x0080, 0x0001, 0x2001]),
    );

    let report = cleanup_ephemeral_boot_slots(&mut backend);
    assert_eq!(report.removed_slots, vec![0x0080, 0x0082]);
    assert!(report.cleared_boot_next);
    assert_eq!(report.pruned_from_boot_order, vec![0x0080]);
    assert!(report.warnings.is_empty());

    // Ephemeral slots & BootNext pointing to them are gone
    assert!(
        backend
            .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "Boot0080")
            .is_none()
    );
    assert!(
        backend
            .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "Boot0082")
            .is_none()
    );
    assert!(
        backend
            .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "BootNext")
            .is_none()
    );

    // BootOrder retains OS + Insyde entries in original order without 0x0080
    let (raw_order, _) = backend
        .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "BootOrder")
        .unwrap();
    assert_eq!(
        decode_boot_order(raw_order).unwrap(),
        vec![0x0002, 0x0001, 0x2001]
    );

    // Non-ephemeral entries untouched (SteamOS, DeckBoot, Insyde Boot2001, impostor without magic, corrupt Boot0009)
    for kept in [0x0001u16, 0x0002, 0x0009, 0x0081, 0x2001] {
        let name = format_boot_var_name(kept);
        assert!(
            backend
                .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, &name)
                .is_some(),
            "non-ephemeral {name} must never be deleted"
        );
    }

    // If BootNext points to a non-ephemeral entry (e.g. SteamOS 0x0001), cleanup MUST keep BootNext
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "BootNext",
        EFI_VARIABLE_NV_BS_RT,
        encode_boot_next(0x0001).to_vec(),
    );
    let second = cleanup_ephemeral_boot_slots(&mut backend);
    assert!(second.removed_slots.is_empty());
    assert!(!second.cleared_boot_next);
    let (raw_next, _) = backend
        .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "BootNext")
        .unwrap();
    assert_eq!(decode_boot_next(raw_next).unwrap(), 0x0001);
}

fn sample_gpt_part_dp(part_uuid: [u8; 16]) -> Vec<u8> {
    let mut dp = Vec::new();
    dp.extend_from_slice(&[0x04, 0x01, 42, 0]); // MEDIA_HARD_DRIVE
    dp.extend_from_slice(&1u32.to_le_bytes());
    dp.extend_from_slice(&2048u64.to_le_bytes());
    dp.extend_from_slice(&524288u64.to_le_bytes());
    dp.extend_from_slice(&part_uuid);
    dp.push(0x02); // GPT
    dp.push(0x02); // GUID signature
    dp.extend_from_slice(&[0x7F, 0xFF, 0x04, 0x00]); // END_ENTIRE
    dp
}

fn sample_target(
    part_uuid: [u8; 16],
    part_uuid_str: &str,
    label: &str,
    file_path: &str,
    media: deckboot_efi::discovery::MediaKind,
) -> deckboot_efi::discovery::BootTarget {
    use deckboot_efi::discovery::{
        BootTarget, PartitionIdentity, TargetKind, canonical_uefi_path_key,
    };
    let canonical = canonical_uefi_path_key(file_path);
    BootTarget {
        id: format!("{part_uuid_str}:{canonical}"),
        label: String::from(label),
        detail: None,
        kind: TargetKind::UapiUki,
        media,
        file_path: String::from(file_path),
        canonical_path_key: canonical,
        partition: PartitionIdentity {
            volume_key: String::from(part_uuid_str),
            part_uuid: Some(part_uuid),
            part_uuid_str: Some(String::from(part_uuid_str)),
            part_label: Some(String::from("esp")),
            partition_number: Some(1),
            partition_start: Some(2048),
            partition_size: Some(524288),
            is_gpt: true,
            is_esp: true,
            device_path_bytes: sample_gpt_part_dp(part_uuid),
            device_path_text: None,
        },
    }
}

#[test]
fn chainload_primary_path_builds_full_device_path_writes_volatile_handoff_disables_watchdog_and_starts_image()
 {
    use boot_config::boot_option::{
        EFI_VARIABLE_NON_VOLATILE, EFI_VARIABLE_VOLATILE_BS_RT,
        extract_load_option_gpt_uuid_and_path,
    };
    use boot_config::handoff::{
        DECKBOOT_HANDOFF_VENDOR_GUID, DECKBOOT_VAR_SOURCE, DECKBOOT_VAR_TARGET_ID,
        DECKBOOT_VAR_TARGET_PART_UUID, DECKBOOT_VAR_TIME_EXEC_USEC, DECKBOOT_VAR_TIME_INIT_USEC,
        DECKBOOT_VAR_VERSION, UAPI_LOADER_VENDOR_GUID, UAPI_VAR_LOADER_DEVICE_PART_UUID,
        UAPI_VAR_LOADER_FEATURES, UAPI_VAR_LOADER_INFO, UAPI_VAR_LOADER_TIME_EXEC_USEC,
        UAPI_VAR_LOADER_TIME_INIT_USEC, decode_handoff_string, decode_handoff_u64_decimal,
        decode_loader_features,
    };
    use deckboot_efi::boot_exec::{BootExecContext, ChainloadOutcome, execute_chainload};
    use deckboot_efi::discovery::MediaKind;

    let part_uuid = [
        0x01, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x40, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x01,
    ];
    let target = sample_target(
        part_uuid,
        "10000001-0000-4000-8000-000000000001",
        "SteamOS",
        "\\EFI\\steamos\\steamcl.efi",
        MediaKind::Internal,
    );

    let mut backend = FakeBootExecBackend {
        clock_usec: 50_000,
        loader_part_uuid: Some(String::from("e612f95e-45b4-4a41-a947-ff7bfe845b8c")),
        ..FakeBootExecBackend::default()
    };
    let ctx = BootExecContext::new("0.1.0", 12_345);

    let outcome = execute_chainload(&mut backend, &target, &ctx)
        .expect("chainload must succeed when load_image and start_image succeed");

    // Watchdog disabled before handoff
    assert!(backend.watchdog_disabled);

    // Zero NON_VOLATILE flash writes occurred during chainload!
    assert_eq!(backend.nv_write_count, 0);
    assert!(!backend.set_log.is_empty());
    for (_, name, attrs) in &backend.set_log {
        assert_eq!(
            *attrs, EFI_VARIABLE_VOLATILE_BS_RT,
            "chainload var {name} must be strictly volatile BS|RT"
        );
        assert_eq!(*attrs & EFI_VARIABLE_NON_VOLATILE, 0);
    }

    // Complete partition + FilePath DevicePath was passed to LoadImage
    assert_eq!(backend.loaded_device_paths.len(), 1);
    let (dp_uuid, dp_path) = extract_load_option_gpt_uuid_and_path(&backend.loaded_device_paths[0]);
    assert_eq!(dp_uuid, Some(part_uuid));
    assert_eq!(dp_path.as_deref(), Some("\\EFI\\steamos\\steamcl.efi"));
    assert_eq!(backend.started_handles, vec![1]);
    // Image cleanly unloaded after start_image returns
    assert_eq!(backend.unloaded_handles, vec![1]);

    // Verify UAPI + DeckBoot volatile handoff variables written
    let check_str = |vendor: [u8; 16], name: &str, expected: &str| {
        let (data, attrs) = backend
            .get_var_raw(vendor, name)
            .unwrap_or_else(|| panic!("missing volatile var {name}"));
        assert_eq!(*attrs, EFI_VARIABLE_VOLATILE_BS_RT);
        assert_eq!(decode_handoff_string(data).as_deref(), Some(expected));
    };
    check_str(
        UAPI_LOADER_VENDOR_GUID,
        UAPI_VAR_LOADER_INFO,
        "DeckBoot 0.1.0",
    );
    check_str(
        UAPI_LOADER_VENDOR_GUID,
        UAPI_VAR_LOADER_DEVICE_PART_UUID,
        "e612f95e-45b4-4a41-a947-ff7bfe845b8c",
    );
    check_str(DECKBOOT_HANDOFF_VENDOR_GUID, DECKBOOT_VAR_VERSION, "0.1.0");
    check_str(
        DECKBOOT_HANDOFF_VENDOR_GUID,
        DECKBOOT_VAR_SOURCE,
        "chainload",
    );
    check_str(
        DECKBOOT_HANDOFF_VENDOR_GUID,
        DECKBOOT_VAR_TARGET_ID,
        &target.id,
    );
    check_str(
        DECKBOOT_HANDOFF_VENDOR_GUID,
        DECKBOOT_VAR_TARGET_PART_UUID,
        "10000001-0000-4000-8000-000000000001",
    );

    let (init_raw, _) = backend
        .get_var_raw(UAPI_LOADER_VENDOR_GUID, UAPI_VAR_LOADER_TIME_INIT_USEC)
        .unwrap();
    let (exec_raw, _) = backend
        .get_var_raw(UAPI_LOADER_VENDOR_GUID, UAPI_VAR_LOADER_TIME_EXEC_USEC)
        .unwrap();
    assert_eq!(decode_handoff_u64_decimal(init_raw), Some(12_345));
    assert_eq!(decode_handoff_u64_decimal(exec_raw), Some(51_000));

    let (db_init, _) = backend
        .get_var_raw(DECKBOOT_HANDOFF_VENDOR_GUID, DECKBOOT_VAR_TIME_INIT_USEC)
        .unwrap();
    let (db_exec, _) = backend
        .get_var_raw(DECKBOOT_HANDOFF_VENDOR_GUID, DECKBOOT_VAR_TIME_EXEC_USEC)
        .unwrap();
    assert_eq!(decode_handoff_u64_decimal(db_init), Some(12_345));
    assert_eq!(decode_handoff_u64_decimal(db_exec), Some(51_000));

    let (feat_raw, _) = backend
        .get_var_raw(UAPI_LOADER_VENDOR_GUID, UAPI_VAR_LOADER_FEATURES)
        .unwrap();
    assert_eq!(decode_loader_features(feat_raw), Some(0));

    match outcome {
        ChainloadOutcome::ReturnedToMenu { handoff, .. } => {
            assert!(handoff.warnings.is_empty());
            assert!(handoff.written_count >= 11);
        }
    }
}

#[test]
fn chainload_synchronous_failures_return_structured_errors_and_unload_loaded_image() {
    use deckboot_efi::boot_exec::{BootExecContext, ChainloadStage, execute_chainload};
    use deckboot_efi::discovery::MediaKind;

    let part_uuid = [0x22u8; 16];
    let target = sample_target(
        part_uuid,
        "22222222-2222-2222-2222-222222222222",
        "Windows Boot Manager",
        "\\EFI\\Microsoft\\Boot\\bootmgfw.efi",
        MediaKind::Internal,
    );
    let ctx = BootExecContext::new("0.1.0", 5_000);

    // Case 1: load_image fails (e.g. NOT_FOUND or SECURITY_VIOLATION)
    let mut load_fail_backend = FakeBootExecBackend {
        load_error: Some(BackendError::new(
            BackendErrorKind::NotFound,
            "EFI_NOT_FOUND loading bootmgfw.efi",
        )),
        ..FakeBootExecBackend::default()
    };
    let err = execute_chainload(&mut load_fail_backend, &target, &ctx)
        .expect_err("load_image error must propagate cleanly");
    assert_eq!(err.stage, ChainloadStage::LoadImage);
    assert!(err.can_fallback_to_bootnext);
    assert!(err.message.contains("Windows Boot Manager"));
    assert!(load_fail_backend.started_handles.is_empty());
    assert!(load_fail_backend.unloaded_handles.is_empty());
    assert_eq!(load_fail_backend.nv_write_count, 0);
    assert!(
        load_fail_backend.vars.is_empty(),
        "a failed LoadImage cannot publish a handoff"
    );

    // Case 2: start_image fails -> MUST unload the loaded image handle cleanly
    let mut start_fail_backend = FakeBootExecBackend {
        start_error: Some(BackendError::new(
            BackendErrorKind::LoadError,
            "EFI_LOAD_ERROR starting image",
        )),
        ..FakeBootExecBackend::default()
    };
    let err = execute_chainload(&mut start_fail_backend, &target, &ctx)
        .expect_err("start_image error must propagate cleanly");
    assert_eq!(err.stage, ChainloadStage::StartImage);
    assert!(err.can_fallback_to_bootnext);
    assert_eq!(start_fail_backend.started_handles, vec![1]);
    assert_eq!(
        start_fail_backend.unloaded_handles,
        vec![1],
        "loaded image must be unloaded when start_image returns an error"
    );
    assert_eq!(start_fail_backend.nv_write_count, 0);
    assert!(
        start_fail_backend.vars.is_empty(),
        "a failed StartImage must retract the failed handoff"
    );

    // Case 3: missing partition DevicePath -> fails at BuildDevicePath
    let mut bad_target = target;
    bad_target.partition.device_path_bytes.clear();
    let mut dp_fail_backend = FakeBootExecBackend::default();
    let err = execute_chainload(&mut dp_fail_backend, &bad_target, &ctx)
        .expect_err("empty partition DevicePath must fail before LoadImage");
    assert_eq!(err.stage, ChainloadStage::BuildDevicePath);
    assert!(!err.can_fallback_to_bootnext);
    assert!(dp_fail_backend.loaded_device_paths.is_empty());
}

#[test]
fn bootnext_reuses_existing_firmware_entry_when_gpt_uuid_and_path_match() {
    use boot_config::handoff::{
        DECKBOOT_HANDOFF_VENDOR_GUID, DECKBOOT_VAR_SOURCE, decode_handoff_string,
    };
    use deckboot_efi::boot_exec::{BootExecContext, BootNextSlotKind, execute_bootnext};
    use deckboot_efi::discovery::MediaKind;

    let part_uuid = [0x33u8; 16];
    let target = sample_target(
        part_uuid,
        "33333333-3333-3333-3333-333333333333",
        "SteamOS",
        "\\EFI\\steamos\\steamcl.efi",
        MediaKind::Internal,
    );

    // Existing firmware Boot0001 with different casing in FilePath (\efi\SteamOS\STEAMCL.EFI)
    let existing_dp = append_file_path_node_bytes(
        &sample_gpt_part_dp(part_uuid),
        "\\efi\\SteamOS\\STEAMCL.EFI",
    )
    .unwrap();
    let existing_opt = EfiLoadOption::new_active("SteamOS", existing_dp, Vec::new())
        .encode()
        .unwrap();

    let mut backend = FakeBootExecBackend::default();
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot0001",
        EFI_VARIABLE_NV_BS_RT,
        existing_opt,
    );
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "BootOrder",
        EFI_VARIABLE_NV_BS_RT,
        encode_boot_order(&[0x0002, 0x0001]),
    );

    let ctx = BootExecContext::new("0.1.0", 1_000);
    let outcome = execute_bootnext(&mut backend, &target, &ctx).expect("bootnext must succeed");

    assert_eq!(
        outcome.slot_kind,
        BootNextSlotKind::ExistingFirmwareEntry(0x0001)
    );
    assert_eq!(outcome.boot_num, 0x0001);
    assert_eq!(backend.resets, vec![ResetKind::Warm]);
    assert!(backend.watchdog_disabled);

    // BootNext points to existing 0x0001; NO ephemeral Boot0080 created; BootOrder unchanged
    let (raw_next, next_attrs) = backend
        .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "BootNext")
        .unwrap();
    assert_eq!(*next_attrs, EFI_VARIABLE_NV_BS_RT);
    assert_eq!(decode_boot_next(raw_next).unwrap(), 0x0001);
    assert!(
        backend
            .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "Boot0080")
            .is_none()
    );

    let (raw_order, _) = backend
        .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "BootOrder")
        .unwrap();
    assert_eq!(decode_boot_order(raw_order).unwrap(), vec![0x0002, 0x0001]);

    // Only 1 NV write occurred (BootNext itself); all handoff vars remained volatile
    assert_eq!(backend.nv_write_count, 1);
    let (src_data, _) = backend
        .get_var_raw(DECKBOOT_HANDOFF_VENDOR_GUID, DECKBOOT_VAR_SOURCE)
        .unwrap();
    assert_eq!(decode_handoff_string(src_data).as_deref(), Some("bootnext"));
}

#[test]
fn bootnext_external_target_exclusively_reuses_single_ephemeral_slot_without_touching_bootorder() {
    use boot_config::boot_option::extract_load_option_gpt_uuid_and_path;
    use deckboot_efi::boot_exec::{BootExecContext, BootNextSlotKind, execute_bootnext};
    use deckboot_efi::discovery::MediaKind;

    let usb_uuid_a = [0x44u8; 16];
    let usb_uuid_b = [0x55u8; 16];
    let target_a = sample_target(
        usb_uuid_a,
        "44444444-4444-4444-4444-444444444444",
        "USB Linux A",
        "\\EFI\\BOOT\\BOOTX64.EFI",
        MediaKind::External,
    );
    let target_b = sample_target(
        usb_uuid_b,
        "55555555-5555-5555-5555-555555555555",
        "SD Windows B",
        "\\EFI\\Microsoft\\Boot\\bootmgfw.efi",
        MediaKind::SdCard,
    );

    let mut backend = FakeBootExecBackend::default();
    let insyde = EfiLoadOption::new_active("EFI USB Device", end_entire_dp(), vec![0x52, 0x43])
        .encode()
        .unwrap();
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot2001",
        EFI_VARIABLE_NV_BS_RT,
        insyde,
    );
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "BootOrder",
        EFI_VARIABLE_NV_BS_RT,
        encode_boot_order(&[0x0001, 0x2001]),
    );

    let ctx = BootExecContext::new("0.1.0", 2_000);

    // First external BootNext allocates Boot0080
    let first = execute_bootnext(&mut backend, &target_a, &ctx).unwrap();
    assert_eq!(
        first.slot_kind,
        BootNextSlotKind::EphemeralSlot {
            slot: 0x0080,
            reused_existing: false,
        }
    );
    assert_eq!(first.boot_num, 0x0080);

    // BootOrder MUST NOT include 0x0080!
    let (raw_order, _) = backend
        .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "BootOrder")
        .unwrap();
    assert_eq!(decode_boot_order(raw_order).unwrap(), vec![0x0001, 0x2001]);

    // Second external BootNext for a DIFFERENT target MUST reuse Boot0080 (single slot only!)
    let second = execute_bootnext(&mut backend, &target_b, &ctx).unwrap();
    assert_eq!(
        second.slot_kind,
        BootNextSlotKind::EphemeralSlot {
            slot: 0x0080,
            reused_existing: true,
        }
    );
    assert_eq!(second.boot_num, 0x0080);
    assert!(
        backend
            .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "Boot0081")
            .is_none()
    );

    // Boot0080 now points to target_b and retains ephemeral marker
    let (raw_slot, slot_attrs) = backend
        .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "Boot0080")
        .unwrap();
    assert_eq!(*slot_attrs, EFI_VARIABLE_NV_BS_RT);
    let decoded = EfiLoadOption::decode(raw_slot).unwrap();
    assert!(decoded.is_ephemeral());
    let (dp_uuid, dp_path) = extract_load_option_gpt_uuid_and_path(&decoded.file_path_list);
    assert_eq!(dp_uuid, Some(usb_uuid_b));
    assert_eq!(
        dp_path.as_deref(),
        Some("\\EFI\\Microsoft\\Boot\\bootmgfw.efi")
    );

    // BootNext points to 0x0080 and Warm reset was invoked twice
    let (raw_next, _) = backend
        .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "BootNext")
        .unwrap();
    assert_eq!(decode_boot_next(raw_next).unwrap(), 0x0080);
    assert_eq!(backend.resets, vec![ResetKind::Warm, ResetKind::Warm]);

    // Subsequent startup cleanup cleans Boot0080 & BootNext cleanly
    let cleanup = cleanup_ephemeral_boot_slots(&mut backend);
    assert_eq!(cleanup.removed_slots, vec![0x0080]);
    assert!(cleanup.cleared_boot_next);
}

#[test]
fn per_target_bootnext_preference_persists_and_routes_subsequent_boots() {
    use deckboot_efi::boot_exec::{
        BootExecContext, BootExecutionOutcome, BootMethod, BootMethodPreferenceStore,
        MemoryBootMethodPreferences, execute_target_with_preference,
        fallback_to_bootnext_and_remember,
    };
    use deckboot_efi::discovery::MediaKind;

    let target_a = sample_target(
        [0x66u8; 16],
        "66666666-6666-6666-6666-666666666666",
        "Problematic USB",
        "\\EFI\\BOOT\\BOOTX64.EFI",
        MediaKind::External,
    );
    let target_b = sample_target(
        [0x77u8; 16],
        "77777777-7777-7777-7777-777777777777",
        "SteamOS",
        "\\EFI\\steamos\\steamcl.efi",
        MediaKind::Internal,
    );

    let mut prefs = MemoryBootMethodPreferences::default();
    assert_eq!(prefs.preferred_method(&target_a.id), BootMethod::Chainload);
    assert_eq!(prefs.preferred_method(&target_b.id), BootMethod::Chainload);

    let ctx = BootExecContext::new("0.1.0", 3_000);
    let mut backend = FakeBootExecBackend::default();

    // User triggers one-click fallback + remember for target_a
    let fallback_out =
        fallback_to_bootnext_and_remember(&mut backend, &target_a, &ctx, &mut prefs, true).unwrap();
    assert_eq!(fallback_out.boot_num, 0x0080);
    assert_eq!(prefs.preferred_method(&target_a.id), BootMethod::BootNext);
    assert_eq!(prefs.preferred_method(&target_b.id), BootMethod::Chainload);

    // Next boot of target_a routes straight to BootNext without calling load_image
    let out_a = execute_target_with_preference(&mut backend, &target_a, &ctx, &prefs).unwrap();
    assert!(matches!(out_a, BootExecutionOutcome::BootNext(_)));
    assert!(backend.loaded_device_paths.is_empty());

    // Boot of target_b still takes Chainload Primary Path
    let out_b = execute_target_with_preference(&mut backend, &target_b, &ctx, &prefs).unwrap();
    assert!(matches!(out_b, BootExecutionOutcome::Chainload(_)));
    assert_eq!(backend.loaded_device_paths.len(), 1);
}

#[test]
fn reboot_to_firmware_ui_checks_os_indications_supported_and_preserves_existing_bits() {
    use boot_config::boot_option::{EFI_VARIABLE_VOLATILE_BS_RT, decode_u64_le, encode_u64_le};
    use deckboot_efi::boot_exec::{FirmwareUiError, reboot_to_firmware_ui};

    // Case 1: OsIndicationsSupported absent -> Unsupported, zero writes, zero resets
    let mut unsupported_backend = FakeBootExecBackend::default();
    assert_eq!(
        reboot_to_firmware_ui(&mut unsupported_backend),
        Err(FirmwareUiError::Unsupported)
    );
    assert_eq!(unsupported_backend.nv_write_count, 0);
    assert!(unsupported_backend.resets.is_empty());

    // Case 2: OsIndicationsSupported present but bit 0 clear -> Unsupported
    unsupported_backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "OsIndicationsSupported",
        EFI_VARIABLE_VOLATILE_BS_RT,
        encode_u64_le(0x0000_0000_0000_001E).to_vec(),
    );
    assert_eq!(
        reboot_to_firmware_ui(&mut unsupported_backend),
        Err(FirmwareUiError::Unsupported)
    );
    assert_eq!(unsupported_backend.nv_write_count, 0);
    assert!(unsupported_backend.resets.is_empty());

    // Case 3: Supported + existing OsIndications = 0x10 -> ORs bit 0 -> 0x11 (NV|BS|RT) + Warm reset
    let mut supported_backend = FakeBootExecBackend::default();
    supported_backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "OsIndicationsSupported",
        EFI_VARIABLE_VOLATILE_BS_RT,
        encode_u64_le(0x0000_0000_0000_001F).to_vec(),
    );
    supported_backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "OsIndications",
        EFI_VARIABLE_NV_BS_RT,
        encode_u64_le(0x0000_0000_0000_0010).to_vec(),
    );

    reboot_to_firmware_ui(&mut supported_backend).expect("firmware UI reboot must succeed");
    assert!(supported_backend.watchdog_disabled);
    assert_eq!(supported_backend.resets, vec![ResetKind::Warm]);

    let (raw_ind, attrs) = supported_backend
        .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "OsIndications")
        .unwrap();
    assert_eq!(*attrs, EFI_VARIABLE_NV_BS_RT);
    assert_eq!(decode_u64_le(raw_ind).unwrap(), 0x0000_0000_0000_0011);
}

#[test]
fn prepare_bootnext_collapses_duplicate_stale_ephemeral_slots_and_handles_non_gpt_targets() {
    use deckboot_efi::boot_exec::{BootExecContext, BootNextSlotKind, prepare_bootnext};
    use deckboot_efi::discovery::{BootTarget, MediaKind, PartitionIdentity, TargetKind};

    let mbr_part_dp = vec![
        0x03, 0x05, 0x06, 0x00, 0x01, 0x00, // MESSAGING_USB
        0x7F, 0xFF, 0x04, 0x00, // END_ENTIRE
    ];
    let mbr_target = BootTarget {
        id: String::from("dp-usb:\\EFI\\BOOT\\BOOTX64.EFI"),
        label: String::from("MBR USB"),
        detail: None,
        kind: TargetKind::Fallback,
        media: MediaKind::External,
        file_path: String::from("\\EFI\\BOOT\\BOOTX64.EFI"),
        canonical_path_key: String::from("\\EFI\\BOOT\\BOOTX64.EFI"),
        partition: PartitionIdentity {
            volume_key: String::from("dp-usb"),
            part_uuid: None,
            part_uuid_str: None,
            part_label: None,
            partition_number: None,
            partition_start: None,
            partition_size: None,
            is_gpt: false,
            is_esp: false,
            device_path_bytes: mbr_part_dp,
            device_path_text: None,
        },
    };

    let mut backend = FakeBootExecBackend::default();
    let eph = EfiLoadOption::new_ephemeral(end_entire_dp())
        .encode()
        .unwrap();
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot0084",
        EFI_VARIABLE_NV_BS_RT,
        eph.clone(),
    );
    backend.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot0089",
        EFI_VARIABLE_NV_BS_RT,
        eph,
    );

    let ctx = BootExecContext::new("0.1.0", 500);
    let out = prepare_bootnext(&mut backend, &mbr_target, &ctx).unwrap();
    assert_eq!(
        out.slot_kind,
        BootNextSlotKind::EphemeralSlot {
            slot: 0x0084,
            reused_existing: true,
        }
    );
    assert!(
        backend
            .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "Boot0084")
            .is_some()
    );
    assert!(
        backend
            .get_var_raw(EFI_GLOBAL_VARIABLE_GUID, "Boot0089")
            .is_none(),
        "extra stale ephemeral slot must be deleted to enforce single-slot exclusivity"
    );
    assert!(backend.resets.is_empty(), "prepare_bootnext must not reset");
}

#[test]
fn cleanup_never_aliases_boot_names_or_reclaims_firmware_reserved_slots() {
    let mut fw = FakeBootExecBackend::default();
    let temp = EfiLoadOption::new_ephemeral(end_entire_dp())
        .encode()
        .unwrap();
    let native = EfiLoadOption::new_active("Windows", end_entire_dp(), vec![])
        .encode()
        .unwrap();
    fw.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot008A",
        EFI_VARIABLE_NV_BS_RT,
        native,
    );
    fw.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot008a",
        EFI_VARIABLE_NV_BS_RT,
        temp.clone(),
    );
    fw.seed_var(
        EFI_GLOBAL_VARIABLE_GUID,
        "Boot2001",
        EFI_VARIABLE_NV_BS_RT,
        temp,
    );
    let before = fw.vars.clone();
    let result = cleanup_ephemeral_boot_slots(&mut fw);
    assert!(result.removed_slots.is_empty());
    assert_eq!(fw.vars, before);
    assert_eq!(
        boot_config::boot_option::choose_ephemeral_boot_slot(&[(0x2001, true)]),
        Some(0x80)
    );
}

#[test]
fn failed_bootnext_preparation_leaves_no_new_slot_or_silent_failure() {
    use deckboot_efi::boot_exec::{BootExecContext, prepare_bootnext};
    let ctx = BootExecContext::new("0.1.0", 1);
    let target = sample_target(
        [7; 16],
        "usb",
        "USB",
        r"\EFI\Boot\Bootx64.efi",
        deckboot_efi::discovery::MediaKind::External,
    );
    for mut fw in [
        FakeBootExecBackend {
            fail_read: Some("Boot0081"),
            ..Default::default()
        },
        FakeBootExecBackend {
            fail_delete: Some("Boot0082"),
            ..Default::default()
        },
        FakeBootExecBackend {
            fail_write: Some("BootNext"),
            ..Default::default()
        },
    ] {
        if fw.fail_write.is_none() {
            for name in ["Boot0081", "Boot0082"] {
                fw.seed_var(
                    EFI_GLOBAL_VARIABLE_GUID,
                    name,
                    EFI_VARIABLE_NV_BS_RT,
                    EfiLoadOption::new_ephemeral(end_entire_dp())
                        .encode()
                        .unwrap(),
                );
            }
        }
        let before = fw.vars.clone();
        assert!(prepare_bootnext(&mut fw, &target, &ctx).is_err());
        assert_eq!(fw.vars, before);
    }
}

#[test]
fn bootnext_does_not_reuse_an_inactive_or_truncated_load_option() {
    use deckboot_efi::boot_exec::{BootExecContext, BootNextSlotKind, prepare_bootnext};
    let target = sample_target(
        [7; 16],
        "usb",
        "USB",
        r"\EFI\Boot\Bootx64.efi",
        deckboot_efi::discovery::MediaKind::External,
    );
    for fault in ["truncated", "inactive", "wrong partition", "wrong disk"] {
        let mut fw = FakeBootExecBackend::default();
        let mut path =
            append_file_path_node_bytes(&sample_gpt_part_dp([7; 16]), &target.file_path).unwrap();
        if fault == "truncated" {
            path.pop();
        } else if fault == "wrong partition" {
            path[4..8].copy_from_slice(&99_u32.to_le_bytes());
        } else if fault == "wrong disk" {
            path.splice(0..0, [3, 5, 6, 0, 2, 1]);
        }
        let mut opt = EfiLoadOption::new_active("USB", path, vec![]);
        if fault == "inactive" {
            opt.attributes = 0;
        }
        fw.seed_var(
            EFI_GLOBAL_VARIABLE_GUID,
            "Boot0001",
            EFI_VARIABLE_NV_BS_RT,
            opt.encode().unwrap(),
        );
        let out = prepare_bootnext(&mut fw, &target, &BootExecContext::new("0.1.0", 1)).unwrap();
        assert!(matches!(
            out.slot_kind,
            BootNextSlotKind::EphemeralSlot { .. }
        ));
    }
}

#[test]
fn recheck_dangling_order_slot_must_not_become_persistent_default() {
    use deckboot_efi::boot_exec::{BootExecContext, prepare_bootnext};
    let target = sample_target(
        [7; 16],
        "usb",
        "USB",
        r"\EFI\Boot\Bootx64.efi",
        deckboot_efi::discovery::MediaKind::External,
    );
    let mut fw = FakeBootExecBackend::default();
    let g = EFI_GLOBAL_VARIABLE_GUID;
    fw.seed_var(
        g,
        "Boot0080",
        EFI_VARIABLE_NV_BS_RT,
        EfiLoadOption::new_ephemeral(end_entire_dp())
            .encode()
            .unwrap(),
    );
    fw.seed_var(
        g,
        "Boot0001",
        EFI_VARIABLE_NV_BS_RT,
        EfiLoadOption::new_active("SteamOS", end_entire_dp(), vec![])
            .encode()
            .unwrap(),
    );
    fw.seed_var(
        g,
        "BootOrder",
        EFI_VARIABLE_NV_BS_RT,
        encode_boot_order(&[0x80, 1]),
    );
    fw.fail_write = Some("BootOrder");
    let report = cleanup_ephemeral_boot_slots(&mut fw);
    assert!(!report.warnings.is_empty());
    let res = prepare_bootnext(&mut fw, &target, &BootExecContext::new("0.1.0", 1));
    if let Ok(o) = res {
        let order = decode_boot_order(&fw.get_var_raw(g, "BootOrder").unwrap().0).unwrap();
        let next = decode_boot_next(&fw.get_var_raw(g, "BootNext").unwrap().0).unwrap();
        assert!(
            !order.contains(&next),
            "BootOrder={order:X?}, BootNext={next:X}, outcome={:?}",
            o.slot_kind
        );
    }
}

#[test]
fn bootnext_reserves_missing_slots_and_preserves_failed_reference_cleanup() {
    use deckboot_efi::boot_exec::{BootExecContext, prepare_bootnext};
    let target = sample_target(
        [7; 16],
        "usb",
        "USB",
        r"\EFI\Boot\Bootx64.efi",
        deckboot_efi::discovery::MediaKind::External,
    );
    let mut fw = FakeBootExecBackend::default();
    let g = EFI_GLOBAL_VARIABLE_GUID;
    fw.seed_var(
        g,
        "BootOrder",
        EFI_VARIABLE_NV_BS_RT,
        encode_boot_order(&[0x80, 1]),
    );
    fw.seed_var(
        g,
        "BootNext",
        EFI_VARIABLE_NV_BS_RT,
        0x81u16.to_le_bytes().to_vec(),
    );
    let context = BootExecContext::new("0.1.0", 1);
    prepare_bootnext(&mut fw, &target, &context).unwrap();
    assert!(fw.get_var_raw(g, "Boot0080").is_none());
    assert!(fw.get_var_raw(g, "Boot0081").is_none());
    assert!(fw.get_var_raw(g, "Boot0082").is_some());
    fw.fail_delete = Some("BootNext");
    let report = cleanup_ephemeral_boot_slots(&mut fw);
    assert!(!report.warnings.is_empty());
    assert!(report.removed_slots.is_empty());
    assert!(fw.get_var_raw(g, "Boot0082").is_some());
}

#[test]
fn cloned_guid_does_not_reuse_another_disk_or_an_ambiguous_short_path() {
    use deckboot_efi::boot_exec::{BootExecContext, BootNextSlotKind, prepare_bootnext};
    let uuid = [0x11; 16];
    let mut target = sample_target(
        uuid,
        "uuid",
        "Windows",
        r"\EFI\Microsoft\Boot\bootmgfw.efi",
        deckboot_efi::discovery::MediaKind::External,
    );
    target.partition.volume_key = "uuid@123456789abcdef0".into();
    target
        .partition
        .device_path_bytes
        .splice(..0, [3, 5, 6, 0, 1, 0]);
    let mut fw = FakeBootExecBackend::default();
    for (name, prefix) in [("Boot0001", vec![]), ("Boot0002", vec![3, 5, 6, 0, 2, 0])] {
        let mut hd = sample_gpt_part_dp(uuid);
        hd.splice(..0, prefix);
        let path = append_file_path_node_bytes(&hd, &target.file_path).unwrap();
        fw.seed_var(
            EFI_GLOBAL_VARIABLE_GUID,
            name,
            EFI_VARIABLE_NV_BS_RT,
            EfiLoadOption::new_active("Windows", path, vec![])
                .encode()
                .unwrap(),
        );
    }
    let result = prepare_bootnext(&mut fw, &target, &BootExecContext::new("0.1.0", 1)).unwrap();
    assert!(matches!(
        result.slot_kind,
        BootNextSlotKind::EphemeralSlot { .. }
    ));
}

#[test]
fn application_category_entries_are_not_bootnext_slots_or_cleanup_targets() {
    use deckboot_efi::boot_exec::{BootExecContext, BootNextSlotKind, prepare_bootnext};
    let target = sample_target(
        [0x77; 16],
        "disk",
        "SteamOS",
        r"\EFI\steamos\steamcl.efi",
        deckboot_efi::discovery::MediaKind::Internal,
    );
    let mut fw = FakeBootExecBackend::default();
    let path = append_file_path_node_bytes(&target.partition.device_path_bytes, &target.file_path)
        .unwrap();
    for (name, mut opt) in [
        (
            "Boot0001",
            EfiLoadOption::new_active("SteamOS", path.clone(), vec![]),
        ),
        ("Boot0080", EfiLoadOption::new_ephemeral(path)),
    ] {
        opt.attributes |= 0x100;
        fw.seed_var(
            EFI_GLOBAL_VARIABLE_GUID,
            name,
            EFI_VARIABLE_NV_BS_RT,
            opt.encode().unwrap(),
        );
    }
    let original = fw.vars.clone();
    assert!(
        cleanup_ephemeral_boot_slots(&mut fw)
            .removed_slots
            .is_empty()
    );
    assert_eq!(fw.vars, original);
    let result = prepare_bootnext(&mut fw, &target, &BootExecContext::new("0.1.0", 1)).unwrap();
    assert!(matches!(
        result.slot_kind,
        BootNextSlotKind::EphemeralSlot { slot: 0x81, .. }
    ));
}
