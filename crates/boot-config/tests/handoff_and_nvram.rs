use boot_config::boot_option::{
    EFI_GLOBAL_VARIABLE_GUID, EFI_GLOBAL_VARIABLE_GUID_STR, EFI_OS_INDICATIONS_BOOT_TO_FW_UI,
    EFI_VARIABLE_BOOTSERVICE_ACCESS, EFI_VARIABLE_NON_VOLATILE, EFI_VARIABLE_NV_BS_RT,
    EFI_VARIABLE_RUNTIME_ACCESS, EFI_VARIABLE_VOLATILE_BS_RT, EPHEMERAL_BOOT_DESCRIPTION,
    EPHEMERAL_BOOT_MAGIC, EfiLoadOption, LOAD_OPTION_ACTIVE, LoadOptionError,
    append_file_path_node_bytes, choose_ephemeral_boot_slot, decode_boot_next, decode_boot_order,
    decode_u64_le, encode_boot_next, encode_boot_order, encode_u64_le,
    extract_load_option_gpt_uuid_and_path, format_boot_var_name,
    os_indications_supports_boot_to_fw_ui, os_indications_with_boot_to_fw_ui, parse_boot_var_name,
};

#[test]
fn efi_load_option_encodes_and_decodes_uefi_spec_wire_format() {
    // Independent UEFI Spec §3.1.3 byte vector:
    // Attributes = 0x0000_0001 (LOAD_OPTION_ACTIVE)
    // FilePathListLength = 4 (END_ENTIRE device path node)
    // Description = "DeckBoot\0" (UTF-16LE)
    // FilePathList = [0x7F, 0xFF, 0x04, 0x00]
    // OptionalData = [0xDE, 0xAD, 0xBE, 0xEF]
    let expected_wire: &[u8] = &[
        0x01, 0x00, 0x00, 0x00, // Attributes (u32 LE)
        0x04, 0x00, // FilePathListLength (u16 LE)
        b'D', 0x00, b'e', 0x00, b'c', 0x00, b'k', 0x00, b'B', 0x00, b'o', 0x00, b'o', 0x00, b't',
        0x00, 0x00, 0x00, // "DeckBoot\0" UTF-16LE
        0x7F, 0xFF, 0x04, 0x00, // END_ENTIRE DevicePath node
        0xDE, 0xAD, 0xBE, 0xEF, // OptionalData
    ];

    let opt = EfiLoadOption::new_active(
        "DeckBoot",
        vec![0x7F, 0xFF, 0x04, 0x00],
        vec![0xDE, 0xAD, 0xBE, 0xEF],
    );
    assert_eq!(opt.attributes, LOAD_OPTION_ACTIVE);

    let encoded = opt.encode().expect("valid load option must encode");
    assert_eq!(encoded.as_slice(), expected_wire);

    let decoded = EfiLoadOption::decode(expected_wire).expect("valid wire bytes must decode");
    assert_eq!(decoded, opt);
}

#[test]
fn efi_load_option_rejects_truncated_and_out_of_bounds_inputs() {
    // Shorter than 6-byte header
    assert_eq!(
        EfiLoadOption::decode(&[0x01, 0x00, 0x00]),
        Err(LoadOptionError::Truncated)
    );

    // Missing NUL terminator in UTF-16LE description
    let missing_nul = [0x01, 0x00, 0x00, 0x00, 0x00, 0x00, b'A', 0x00];
    assert_eq!(
        EfiLoadOption::decode(&missing_nul),
        Err(LoadOptionError::InvalidDescription)
    );

    // FilePathListLength exceeds remaining payload bytes
    let oob_fp = [
        0x01, 0x00, 0x00, 0x00, // Attributes
        0x10, 0x00, // Claims 16 bytes of FilePathList
        0x00, 0x00, // Empty description "\0"
        0x7F, 0xFF, 0x04, 0x00, // Only 4 bytes present
    ];
    assert_eq!(
        EfiLoadOption::decode(&oob_fp),
        Err(LoadOptionError::FilePathOutOfBounds)
    );
}

#[test]
fn boot_order_boot_next_and_boot_var_names_match_uefi_spec() {
    assert_eq!(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "8be4df61-93ca-11d2-aa0d-00e098032b8c"
    );
    assert_eq!(
        EFI_GLOBAL_VARIABLE_GUID,
        [
            0x61, 0xdf, 0xe4, 0x8b, 0xca, 0x93, 0xd2, 0x11, 0xaa, 0x0d, 0x00, 0xe0, 0x98, 0x03,
            0x2b, 0x8c
        ]
    );
    assert_eq!(EFI_VARIABLE_VOLATILE_BS_RT, 0x0000_0006);
    assert_eq!(EFI_VARIABLE_NV_BS_RT, 0x0000_0007);
    assert_eq!(
        EFI_VARIABLE_VOLATILE_BS_RT,
        EFI_VARIABLE_BOOTSERVICE_ACCESS | EFI_VARIABLE_RUNTIME_ACCESS
    );
    assert_eq!(EFI_VARIABLE_VOLATILE_BS_RT & EFI_VARIABLE_NON_VOLATILE, 0);

    // BootOrder: [0x0001, 0x2001, 0x0080] -> LE bytes
    let order = [0x0001u16, 0x2001u16, 0x0080u16];
    let raw = encode_boot_order(&order);
    assert_eq!(raw, vec![0x01, 0x00, 0x01, 0x20, 0x80, 0x00]);
    assert_eq!(decode_boot_order(&raw).unwrap(), order);
    assert_eq!(
        decode_boot_order(&[0x01, 0x00, 0x02]),
        Err(LoadOptionError::InvalidLength)
    );

    // BootNext: u16 LE
    assert_eq!(encode_boot_next(0x0080), [0x80, 0x00]);
    assert_eq!(decode_boot_next(&[0x80, 0x00]).unwrap(), 0x0080);
    assert_eq!(
        decode_boot_next(&[0x80]),
        Err(LoadOptionError::InvalidLength)
    );
    assert_eq!(
        decode_boot_next(&[0x80, 0x00, 0x01]),
        Err(LoadOptionError::InvalidLength)
    );

    // BootXXXX variable name formatting & strict parsing
    assert_eq!(format_boot_var_name(0x0001), "Boot0001");
    assert_eq!(format_boot_var_name(0x008A), "Boot008A");
    assert_eq!(format_boot_var_name(0x2003), "Boot2003");
    assert_eq!(parse_boot_var_name("Boot0001"), Some(0x0001));
    assert_eq!(parse_boot_var_name("Boot00AF"), Some(0x00AF));
    assert_eq!(parse_boot_var_name("Boot2003"), Some(0x2003));
    assert_eq!(parse_boot_var_name("BootOrder"), None);
    assert_eq!(parse_boot_var_name("BootNext"), None);
    assert_eq!(parse_boot_var_name("BootCurrent"), None);
    assert_eq!(parse_boot_var_name("Boot001"), None);
    assert_eq!(parse_boot_var_name("Boot00001"), None);
    assert_eq!(parse_boot_var_name("boot0001"), None);
}

#[test]
fn os_indications_helpers_inspect_and_preserve_existing_bits() {
    assert_eq!(EFI_OS_INDICATIONS_BOOT_TO_FW_UI, 0x0000_0000_0000_0001);
    assert!(!os_indications_supports_boot_to_fw_ui(
        0x0000_0000_0000_0000
    ));
    assert!(!os_indications_supports_boot_to_fw_ui(
        0x0000_0000_0000_001E
    ));
    assert!(os_indications_supports_boot_to_fw_ui(0x0000_0000_0000_0001));
    assert!(os_indications_supports_boot_to_fw_ui(0x0000_0000_0000_001F));

    // Preserves upper bits when setting bit 0
    assert_eq!(os_indications_with_boot_to_fw_ui(0), 0x1);
    assert_eq!(os_indications_with_boot_to_fw_ui(0x14), 0x15);

    let encoded = encode_u64_le(0x0102_0304_0506_0708);
    assert_eq!(encoded, [0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01]);
    assert_eq!(decode_u64_le(&encoded).unwrap(), 0x0102_0304_0506_0708);
    assert_eq!(
        decode_u64_le(&[0x01, 0x00]),
        Err(LoadOptionError::InvalidLength)
    );
}

#[test]
fn ephemeral_boot_slot_marker_distinguishes_only_deckboot_temp_entries() {
    assert_eq!(EPHEMERAL_BOOT_DESCRIPTION, "DeckBoot-Temp");
    assert_eq!(EPHEMERAL_BOOT_MAGIC, b"DKBT_EPHEMERAL\0\x01");

    let ephemeral = EfiLoadOption::new_ephemeral(vec![0x7F, 0xFF, 0x04, 0x00]);
    assert!(ephemeral.is_ephemeral());
    assert_eq!(ephemeral.attributes, LOAD_OPTION_ACTIVE);
    assert_eq!(ephemeral.description, "DeckBoot-Temp");
    assert_eq!(ephemeral.optional_data, b"DKBT_EPHEMERAL\0\x01");

    // Roundtrip preserves ephemeral identity
    let encoded = ephemeral.encode().unwrap();
    let decoded = EfiLoadOption::decode(&encoded).unwrap();
    assert!(decoded.is_ephemeral());

    // Description match WITHOUT magic signature must NOT be classified as ephemeral
    let impostor_desc =
        EfiLoadOption::new_active("DeckBoot-Temp", vec![0x7F, 0xFF, 0x04, 0x00], Vec::new());
    assert!(!impostor_desc.is_ephemeral());

    // Magic WITHOUT description match must NOT be classified as ephemeral
    let impostor_magic = EfiLoadOption::new_active(
        "SteamOS",
        vec![0x7F, 0xFF, 0x04, 0x00],
        EPHEMERAL_BOOT_MAGIC.to_vec(),
    );
    assert!(!impostor_magic.is_ephemeral());

    // Insyde Boot2001..2003 and standard OS entries are never ephemeral
    let insyde = EfiLoadOption::new_active(
        "EFI USB Device",
        vec![0x7F, 0xFF, 0x04, 0x00],
        vec![0x52, 0x43],
    );
    assert!(!insyde.is_ephemeral());
}

#[test]
fn choose_ephemeral_boot_slot_reuses_single_slot_and_avoids_insyde_and_os_slots() {
    // Empty NVRAM -> picks 0x0080 (first dedicated safe ephemeral slot)
    assert_eq!(choose_ephemeral_boot_slot(&[]), Some(0x0080));

    // Existing OS & Insyde entries -> skips occupied 0x0080 and picks 0x0081
    let occupied = [
        (0x0001, false),
        (0x0002, false),
        (0x0080, false),
        (0x2001, false),
        (0x2002, false),
        (0x2003, false),
    ];
    assert_eq!(choose_ephemeral_boot_slot(&occupied), Some(0x0081));

    // Existing ephemeral slot -> reuses it (single-slot invariant) instead of allocating another
    let with_existing_ephemeral = [
        (0x0001, false),
        (0x0083, true),
        (0x0085, true),
        (0x2001, false),
    ];
    assert_eq!(
        choose_ephemeral_boot_slot(&with_existing_ephemeral),
        Some(0x0083)
    );

    // Even if 0x0000..=0x0FFF are all occupied, NEVER allocates Insyde 0x2000..=0x2FFF
    let mut crowded: Vec<(u16, bool)> = (0x0000..=0x0FFF).map(|n| (n, false)).collect();
    crowded.push((0x2001, false));
    let picked =
        choose_ephemeral_boot_slot(&crowded).expect("should find slot outside 0x2000..=0x2FFF");
    assert!(
        !(0x2000..=0x2FFF).contains(&picked),
        "must never allocate in Insyde reserved range: 0x{picked:04X}"
    );
}

#[test]
fn device_path_append_and_extract_handles_gpt_hard_drive_and_file_path_nodes() {
    let part_uuid: [u8; 16] = [
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
        0x01,
    ];
    // Hand-constructed MEDIA_HARD_DRIVE (42 bytes) + END_ENTIRE (4 bytes)
    let mut part_dp = Vec::new();
    part_dp.extend_from_slice(&[0x04, 0x01, 42, 0]); // Type=MEDIA(4), SubType=HD(1), Len=42
    part_dp.extend_from_slice(&1u32.to_le_bytes()); // PartitionNumber
    part_dp.extend_from_slice(&2048u64.to_le_bytes()); // PartitionStart
    part_dp.extend_from_slice(&524288u64.to_le_bytes()); // PartitionSize
    part_dp.extend_from_slice(&part_uuid); // GPT GUID
    part_dp.push(0x02); // MBRType = GPT
    part_dp.push(0x02); // SignatureType = GUID
    part_dp.extend_from_slice(&[0x7F, 0xFF, 0x04, 0x00]); // END_ENTIRE

    let full_dp = append_file_path_node_bytes(&part_dp, "\\EFI\\Linux\\test-target.efi")
        .expect("appending FilePath node to partition DevicePath must succeed");

    // Must end with END_ENTIRE
    assert_eq!(&full_dp[full_dp.len() - 4..], &[0x7F, 0xFF, 0x04, 0x00]);
    // Must contain original HD node prefix intact
    assert_eq!(&full_dp[..42], &part_dp[..42]);

    let (extracted_uuid, extracted_path) = extract_load_option_gpt_uuid_and_path(&full_dp);
    assert_eq!(extracted_uuid, Some(part_uuid));
    assert_eq!(
        extracted_path.as_deref(),
        Some("\\EFI\\Linux\\test-target.efi")
    );
}

#[test]
fn volatile_handoff_builds_uapi_and_deckboot_vars_with_strict_zero_nv_bit() {
    use boot_config::handoff::{
        BootHandoffPayload, DECKBOOT_HANDOFF_VENDOR_GUID, DECKBOOT_HANDOFF_VENDOR_GUID_STR,
        DECKBOOT_VAR_DEVICE_PART_UUID, DECKBOOT_VAR_SOURCE, DECKBOOT_VAR_TARGET_ID,
        DECKBOOT_VAR_TARGET_PART_UUID, DECKBOOT_VAR_TIME_EXEC_USEC, DECKBOOT_VAR_TIME_INIT_USEC,
        DECKBOOT_VAR_VERSION, HandoffAttrError, HandoffSource, HandoffVendor,
        UAPI_LOADER_VENDOR_GUID, UAPI_LOADER_VENDOR_GUID_STR, UAPI_VAR_LOADER_DEVICE_PART_UUID,
        UAPI_VAR_LOADER_FEATURES, UAPI_VAR_LOADER_INFO, UAPI_VAR_LOADER_TIME_EXEC_USEC,
        UAPI_VAR_LOADER_TIME_INIT_USEC, assert_volatile_only_attrs, build_handoff_variables,
        decode_handoff_string, decode_handoff_u64_decimal, decode_loader_features,
    };

    // Verify independent UAPI spec GUID & DeckBoot GUID wire bytes (UEFI mixed-endian)
    assert_eq!(
        UAPI_LOADER_VENDOR_GUID_STR,
        "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f"
    );
    assert_eq!(
        UAPI_LOADER_VENDOR_GUID,
        [
            0x82, 0xb0, 0x67, 0x4a, 0x4c, 0x0a, 0xcf, 0x41, 0xb6, 0xc7, 0x44, 0x0b, 0x29, 0xbb,
            0x8c, 0x4f
        ]
    );
    assert_ne!(DECKBOOT_HANDOFF_VENDOR_GUID, UAPI_LOADER_VENDOR_GUID);
    assert_ne!(DECKBOOT_HANDOFF_VENDOR_GUID, EFI_GLOBAL_VARIABLE_GUID);
    assert_eq!(DECKBOOT_HANDOFF_VENDOR_GUID_STR.len(), 36);

    // Hard attribute invariant guard
    assert_eq!(
        assert_volatile_only_attrs(EFI_VARIABLE_VOLATILE_BS_RT),
        Ok(())
    );
    assert_eq!(
        assert_volatile_only_attrs(EFI_VARIABLE_NV_BS_RT),
        Err(HandoffAttrError::NonVolatileForbidden)
    );
    assert_eq!(
        assert_volatile_only_attrs(EFI_VARIABLE_BOOTSERVICE_ACCESS),
        Err(HandoffAttrError::MissingBootOrRuntimeAccess)
    );

    let payload = BootHandoffPayload {
        version: "0.1.0".into(),
        source: HandoffSource::Chainload,
        loader_device_part_uuid: Some("E612F95E-45B4-4A41-A947-FF7BFE845B8C".into()),
        target_id: "10000000-0000-4000-8000-000000000001:\\EFI\\STEAMOS\\STEAMCL.EFI".into(),
        target_part_uuid: Some("10000000-0000-4000-8000-000000000001".into()),
        time_init_usec: 120_500,
        time_exec_usec: 985_250,
        loader_features: 0,
    };

    let vars = build_handoff_variables(&payload);
    assert!(vars.len() >= 11);

    // Every emitted variable MUST be strictly BS|RT volatile with ZERO NON_VOLATILE bit
    for var in &vars {
        assert_eq!(
            var.attributes, EFI_VARIABLE_VOLATILE_BS_RT,
            "handoff var {} had non-volatile or unexpected attrs 0x{:x}",
            var.name, var.attributes
        );
        assert_eq!(var.attributes & EFI_VARIABLE_NON_VOLATILE, 0);
        assert!(var.is_strictly_volatile());
    }

    let find_var = |vendor: HandoffVendor, name: &str| {
        vars.iter()
            .find(|v| v.vendor == vendor && v.name == name)
            .unwrap_or_else(|| panic!("missing handoff variable {vendor:?}::{name}"))
    };

    // UAPI Boot Loader Interface checks (UTF-16LE NUL-terminated wire bytes!)
    let loader_info = find_var(HandoffVendor::UapiLoader, UAPI_VAR_LOADER_INFO);
    assert_eq!(
        loader_info.data,
        "DeckBoot 0.1.0\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<u8>>()
    );
    assert_eq!(
        decode_handoff_string(&loader_info.data).as_deref(),
        Some("DeckBoot 0.1.0")
    );

    let init_uapi = find_var(HandoffVendor::UapiLoader, UAPI_VAR_LOADER_TIME_INIT_USEC);
    assert_eq!(decode_handoff_u64_decimal(&init_uapi.data), Some(120_500));

    let exec_uapi = find_var(HandoffVendor::UapiLoader, UAPI_VAR_LOADER_TIME_EXEC_USEC);
    assert_eq!(decode_handoff_u64_decimal(&exec_uapi.data), Some(985_250));

    let dev_uuid_uapi = find_var(HandoffVendor::UapiLoader, UAPI_VAR_LOADER_DEVICE_PART_UUID);
    assert_eq!(
        decode_handoff_string(&dev_uuid_uapi.data).as_deref(),
        Some("e612f95e-45b4-4a41-a947-ff7bfe845b8c")
    );

    let features = find_var(HandoffVendor::UapiLoader, UAPI_VAR_LOADER_FEATURES);
    assert_eq!(features.data, [0u8; 8]);
    assert_eq!(decode_loader_features(&features.data), Some(0));

    // DeckBoot independent namespace checks
    assert_eq!(
        decode_handoff_string(&find_var(HandoffVendor::DeckBoot, DECKBOOT_VAR_VERSION).data)
            .as_deref(),
        Some("0.1.0")
    );
    assert_eq!(
        decode_handoff_string(&find_var(HandoffVendor::DeckBoot, DECKBOOT_VAR_SOURCE).data)
            .as_deref(),
        Some("chainload")
    );
    assert_eq!(
        decode_handoff_string(&find_var(HandoffVendor::DeckBoot, DECKBOOT_VAR_TARGET_ID).data)
            .as_deref(),
        Some("10000000-0000-4000-8000-000000000001:\\EFI\\STEAMOS\\STEAMCL.EFI")
    );
    assert_eq!(
        decode_handoff_string(
            &find_var(HandoffVendor::DeckBoot, DECKBOOT_VAR_TARGET_PART_UUID).data
        )
        .as_deref(),
        Some("10000000-0000-4000-8000-000000000001")
    );
    assert_eq!(
        decode_handoff_string(
            &find_var(HandoffVendor::DeckBoot, DECKBOOT_VAR_DEVICE_PART_UUID).data
        )
        .as_deref(),
        Some("e612f95e-45b4-4a41-a947-ff7bfe845b8c")
    );
    assert_eq!(
        decode_handoff_u64_decimal(
            &find_var(HandoffVendor::DeckBoot, DECKBOOT_VAR_TIME_INIT_USEC).data
        ),
        Some(120_500)
    );
    assert_eq!(
        decode_handoff_u64_decimal(
            &find_var(HandoffVendor::DeckBoot, DECKBOOT_VAR_TIME_EXEC_USEC).data
        ),
        Some(985_250)
    );

    // BootNext source & optional UUID omission
    let minimal_bootnext = BootHandoffPayload {
        version: "0.1.0".into(),
        source: HandoffSource::BootNext,
        loader_device_part_uuid: None,
        target_id: "mbr-usb:\\EFI\\BOOT\\BOOTX64.EFI".into(),
        target_part_uuid: None,
        time_init_usec: 10,
        time_exec_usec: 20,
        loader_features: 0,
    };
    let bn_vars = build_handoff_variables(&minimal_bootnext);
    assert!(bn_vars.iter().all(|v| v.is_strictly_volatile()));
    assert!(
        !bn_vars
            .iter()
            .any(|v| v.name == UAPI_VAR_LOADER_DEVICE_PART_UUID)
    );
    assert!(
        !bn_vars
            .iter()
            .any(|v| v.name == DECKBOOT_VAR_TARGET_PART_UUID)
    );
    let bn_source = bn_vars
        .iter()
        .find(|v| v.vendor == HandoffVendor::DeckBoot && v.name == DECKBOOT_VAR_SOURCE)
        .unwrap();
    assert_eq!(
        decode_handoff_string(&bn_source.data).as_deref(),
        Some("bootnext")
    );
}
