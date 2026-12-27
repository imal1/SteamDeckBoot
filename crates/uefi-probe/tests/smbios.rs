use uefi_probe::smbios::{
    HardwareProfileHint, SmbiosError, SmbiosSpecVersion, classify_hardware_profile,
    parse_entry_point_21, parse_entry_point_30, parse_system_info,
};

fn build_smbios3_entry_point(
    major: u8,
    minor: u8,
    docrev: u8,
    table_max_size: u32,
    table_address: u64,
) -> [u8; 24] {
    let mut buf = [0u8; 24];
    buf[0..5].copy_from_slice(b"_SM3_");
    buf[6] = 24;
    buf[7] = major;
    buf[8] = minor;
    buf[9] = docrev;
    buf[10] = 0x01; // entry point revision
    buf[12..16].copy_from_slice(&table_max_size.to_le_bytes());
    buf[16..24].copy_from_slice(&table_address.to_le_bytes());
    let sum: u8 = buf.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    buf[5] = 0u8.wrapping_sub(sum);
    buf
}

fn build_smbios21_entry_point(
    major: u8,
    minor: u8,
    table_length: u16,
    table_address: u32,
) -> [u8; 31] {
    let mut buf = [0u8; 31];
    buf[0..4].copy_from_slice(b"_SM_");
    buf[5] = 31;
    buf[6] = major;
    buf[7] = minor;
    buf[16..21].copy_from_slice(b"_DMI_");
    buf[22..24].copy_from_slice(&table_length.to_le_bytes());
    buf[24..28].copy_from_slice(&table_address.to_le_bytes());
    // Intermediate checksum over bytes 16..31 stored at byte 21.
    let inter_sum: u8 = buf[16..31].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    buf[21] = 0u8.wrapping_sub(inter_sum);
    // Main checksum over bytes 0..31 stored at byte 4.
    let sum: u8 = buf.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    buf[4] = 0u8.wrapping_sub(sum);
    buf
}

fn append_structure(table: &mut Vec<u8>, struct_type: u8, formatted_body: &[u8], strings: &[&str]) {
    let formatted_len = u8::try_from(4 + formatted_body.len()).expect("len fits u8");
    table.push(struct_type);
    table.push(formatted_len);
    table.extend_from_slice(&0x0001u16.to_le_bytes()); // handle
    table.extend_from_slice(formatted_body);
    if strings.is_empty() {
        table.extend_from_slice(&[0, 0]);
    } else {
        for s in strings {
            table.extend_from_slice(s.as_bytes());
            table.push(0);
        }
        table.push(0);
    }
}

#[test]
fn parses_valid_smbios_30_entry_point_and_rejects_bad_checksum() {
    let valid = build_smbios3_entry_point(3, 5, 0, 4096, 0x0000_0000_7E12_3000);
    let parsed = parse_entry_point_30(&valid).expect("valid SMBIOS 3.0 entry point");
    assert_eq!(
        parsed.spec,
        SmbiosSpecVersion::V30 {
            major: 3,
            minor: 5,
            docrev: 0
        }
    );
    assert_eq!(parsed.table_address, 0x0000_0000_7E12_3000);
    assert_eq!(parsed.table_length, 4096);

    let mut bad_checksum = valid;
    bad_checksum[12] ^= 0x01;
    assert_eq!(
        parse_entry_point_30(&bad_checksum),
        Err(SmbiosError::InvalidChecksum)
    );

    assert_eq!(
        parse_entry_point_30(&valid[..10]),
        Err(SmbiosError::Truncated)
    );
}

#[test]
fn parses_valid_smbios_21_entry_point_and_rejects_bad_anchor() {
    let valid = build_smbios21_entry_point(2, 8, 2048, 0x000F_1234);
    let parsed = parse_entry_point_21(&valid).expect("valid SMBIOS 2.1 entry point");
    assert_eq!(parsed.spec, SmbiosSpecVersion::V21 { major: 2, minor: 8 });
    assert_eq!(parsed.table_address, 0x000F_1234);
    assert_eq!(parsed.table_length, 2048);

    let mut bad_anchor = valid;
    bad_anchor[0] = b'X';
    assert_eq!(
        parse_entry_point_21(&bad_anchor),
        Err(SmbiosError::InvalidAnchor)
    );
}

#[test]
fn rejects_smbios_21_invalid_dmi_intermediate_anchor_and_checksum() {
    let valid = build_smbios21_entry_point(2, 8, 2048, 0x000F_1234);

    // Corrupt `_DMI_` intermediate anchor while preserving main checksum (bytes 0..31).
    let mut bad_dmi = valid;
    let delta = b'X'.wrapping_sub(bad_dmi[16]);
    bad_dmi[16] = b'X';
    bad_dmi[4] = bad_dmi[4].wrapping_sub(delta);
    assert_eq!(
        bad_dmi.iter().fold(0u8, |acc, &b| acc.wrapping_add(b)),
        0,
        "test precondition: main checksum remains 0"
    );
    assert_eq!(
        parse_entry_point_21(&bad_dmi),
        Err(SmbiosError::InvalidAnchor)
    );

    // Corrupt intermediate checksum (bytes 16..31) while keeping main checksum == 0.
    let mut bad_inter_checksum = valid;
    bad_inter_checksum[21] = bad_inter_checksum[21].wrapping_add(1);
    bad_inter_checksum[4] = bad_inter_checksum[4].wrapping_sub(1);
    assert_eq!(
        bad_inter_checksum
            .iter()
            .fold(0u8, |acc, &b| acc.wrapping_add(b)),
        0,
        "test precondition: main checksum remains 0"
    );
    assert_eq!(
        parse_entry_point_21(&bad_inter_checksum),
        Err(SmbiosError::InvalidChecksum)
    );
}

#[test]
fn extracts_type1_system_and_type2_baseboard_info_for_steam_deck_galileo() {
    let mut table = Vec::new();
    // Type 0 BIOS Information (no strings needed, exercises skipping earlier records)
    append_structure(&mut table, 0, &[0, 0, 0, 0], &[]);
    // Type 1 System Information: manufacturer=1, product=2, version=3, serial=4
    append_structure(
        &mut table,
        1,
        &[1, 2, 3, 4],
        &["Valve", "Galileo", "1", "SERIAL-HIDDEN"],
    );
    // Type 2 Baseboard Information: manufacturer=1, product=2
    append_structure(&mut table, 2, &[1, 2, 0, 0], &["Valve", "Galileo"]);
    // Type 127 End-of-Table
    append_structure(&mut table, 127, &[], &[]);

    let info = parse_system_info(&table);
    assert_eq!(info.manufacturer.as_deref(), Some("Valve"));
    assert_eq!(info.product_name.as_deref(), Some("Galileo"));
    assert_eq!(info.version.as_deref(), Some("1"));
    assert_eq!(info.board_manufacturer.as_deref(), Some("Valve"));
    assert_eq!(info.board_product.as_deref(), Some("Galileo"));
    assert_eq!(
        classify_hardware_profile(&info),
        HardwareProfileHint::SteamDeckOled
    );
}

#[test]
fn classifies_steam_deck_lcd_and_qemu_and_survives_malformed_tables() {
    let mut jupiter = Vec::new();
    append_structure(&mut jupiter, 1, &[1, 2, 3, 0], &["Valve", "Jupiter", "1"]);
    append_structure(&mut jupiter, 127, &[], &[]);
    let jupiter_info = parse_system_info(&jupiter);
    assert_eq!(
        classify_hardware_profile(&jupiter_info),
        HardwareProfileHint::SteamDeckLcd
    );

    let mut qemu = Vec::new();
    append_structure(
        &mut qemu,
        1,
        &[1, 2, 3, 0],
        &["QEMU", "Standard PC (Q35 + ICH9, 2009)", "pc-q35-10.2"],
    );
    append_structure(&mut qemu, 127, &[], &[]);
    let qemu_info = parse_system_info(&qemu);
    assert_eq!(
        classify_hardware_profile(&qemu_info),
        HardwareProfileHint::Qemu
    );

    // Malformed structure with formatted_len < 4 must stop cleanly without panicking.
    let malformed = [1u8, 2, 0, 0, 1, 2, 0, 0];
    let empty = parse_system_info(&malformed);
    assert_eq!(empty.manufacturer, None);
    assert_eq!(
        classify_hardware_profile(&empty),
        HardwareProfileHint::Unknown
    );
}
