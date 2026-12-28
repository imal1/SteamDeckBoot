use crate::model::HelperError;

const DEVICE_TYPE_MEDIA: u8 = 0x04;
const SUBTYPE_MEDIA_HARD_DRIVE: u8 = 0x01;
const DEVICE_TYPE_END: u8 = 0x7F;
const SUBTYPE_END_ENTIRE: u8 = 0xFF;
const HARD_DRIVE_NODE_LEN: u16 = 42;
const PARTITION_FORMAT_GPT: u8 = 0x02;
const SIGNATURE_TYPE_GUID: u8 = 0x02;

/// Parses a standard RFC 4122 UUID string (with or without surrounding `{}`) into UEFI
/// mixed-endian 16-byte wire format (UEFI Spec Appendix A).
pub fn parse_uefi_guid(raw: &str) -> Result<[u8; 16], HelperError> {
    let trimmed = raw
        .trim()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or(raw.trim());

    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() != 5
        || parts[0].len() != 8
        || parts[1].len() != 4
        || parts[2].len() != 4
        || parts[3].len() != 4
        || parts[4].len() != 12
    {
        return Err(HelperError::HostEspInvalid {
            detail: format!("invalid GPT GUID format: {raw}"),
        });
    }

    let d1 = u32::from_str_radix(parts[0], 16).map_err(|_| HelperError::HostEspInvalid {
        detail: format!("invalid GPT GUID hex: {raw}"),
    })?;
    let d2 = u16::from_str_radix(parts[1], 16).map_err(|_| HelperError::HostEspInvalid {
        detail: format!("invalid GPT GUID hex: {raw}"),
    })?;
    let d3 = u16::from_str_radix(parts[2], 16).map_err(|_| HelperError::HostEspInvalid {
        detail: format!("invalid GPT GUID hex: {raw}"),
    })?;
    let d4_hi = u16::from_str_radix(parts[3], 16).map_err(|_| HelperError::HostEspInvalid {
        detail: format!("invalid GPT GUID hex: {raw}"),
    })?;
    let d4_lo = u64::from_str_radix(parts[4], 16).map_err(|_| HelperError::HostEspInvalid {
        detail: format!("invalid GPT GUID hex: {raw}"),
    })?;

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&d1.to_le_bytes());
    out[4..6].copy_from_slice(&d2.to_le_bytes());
    out[6..8].copy_from_slice(&d3.to_le_bytes());
    out[8..10].copy_from_slice(&d4_hi.to_be_bytes());
    let lo_bytes = d4_lo.to_be_bytes();
    out[10..16].copy_from_slice(&lo_bytes[2..8]);
    Ok(out)
}

/// Formats a UEFI mixed-endian 16-byte GUID into canonical lowercase hyphenated string form.
#[must_use]
pub fn format_uefi_guid(guid: &[u8; 16]) -> String {
    let d1 = u32::from_le_bytes([guid[0], guid[1], guid[2], guid[3]]);
    let d2 = u16::from_le_bytes([guid[4], guid[5]]);
    let d3 = u16::from_le_bytes([guid[6], guid[7]]);
    format!(
        "{d1:08x}-{d2:04x}-{d3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        guid[8], guid[9], guid[10], guid[11], guid[12], guid[13], guid[14], guid[15]
    )
}

/// Builds a packed UEFI `HD(partition_number, GPT, part_uuid, start_lba, size_lba)` Media
/// Device Path followed by `END_ENTIRE`, ready for `append_file_path_node_bytes`.
pub fn build_gpt_hd_device_path(
    partition_number: u32,
    partition_start_lba: u64,
    partition_size_lba: u64,
    part_uuid: &str,
) -> Result<Vec<u8>, HelperError> {
    if partition_number == 0 {
        return Err(HelperError::HostEspInvalid {
            detail: "GPT partition number must be >= 1".to_string(),
        });
    }
    let guid = parse_uefi_guid(part_uuid)?;
    if guid == [0u8; 16] {
        return Err(HelperError::HostEspInvalid {
            detail: "GPT partition GUID must be non-zero".to_string(),
        });
    }

    let mut out = Vec::with_capacity(usize::from(HARD_DRIVE_NODE_LEN) + 4);
    out.push(DEVICE_TYPE_MEDIA);
    out.push(SUBTYPE_MEDIA_HARD_DRIVE);
    out.extend_from_slice(&HARD_DRIVE_NODE_LEN.to_le_bytes());
    out.extend_from_slice(&partition_number.to_le_bytes());
    out.extend_from_slice(&partition_start_lba.to_le_bytes());
    out.extend_from_slice(&partition_size_lba.to_le_bytes());
    out.extend_from_slice(&guid);
    out.push(PARTITION_FORMAT_GPT);
    out.push(SIGNATURE_TYPE_GUID);
    out.extend_from_slice(&[DEVICE_TYPE_END, SUBTYPE_END_ENTIRE, 0x04, 0x00]);
    Ok(out)
}
