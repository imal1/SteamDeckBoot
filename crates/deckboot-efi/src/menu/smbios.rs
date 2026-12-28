//! Minimal `no_std` SMBIOS 3.0 / 2.1 Type 1 product name parser used to feed hardware-profile
//! panel rotation detection (`Jupiter` / `Galileo` / external displays) without external crates.

use alloc::string::String;

/// Validated pointer and byte length of the raw SMBIOS structure table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmbiosTableSpan {
    pub table_address: u64,
    pub table_length: usize,
}

/// Parses and validates an SMBIOS 3.0 (64-bit) Entry Point (`_SM3_`).
#[must_use]
pub fn parse_smbios3_entry_point(bytes: &[u8]) -> Option<SmbiosTableSpan> {
    if bytes.len() < 24 || &bytes[0..5] != b"_SM3_" {
        return None;
    }
    let ep_len = usize::from(bytes[6]);
    if ep_len < 24 || ep_len > bytes.len() || checksum(&bytes[..ep_len]) != 0 {
        return None;
    }
    let table_max_size = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    let table_address = u64::from_le_bytes([
        bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
    ]);
    Some(SmbiosTableSpan {
        table_address,
        table_length: table_max_size as usize,
    })
}

/// Parses and validates an SMBIOS 2.1 (32-bit) Entry Point (`_SM_`).
#[must_use]
pub fn parse_smbios21_entry_point(bytes: &[u8]) -> Option<SmbiosTableSpan> {
    if bytes.len() < 31 || &bytes[0..4] != b"_SM_" || &bytes[16..21] != b"_DMI_" {
        return None;
    }
    let ep_len = usize::from(bytes[5]);
    if ep_len < 31
        || ep_len > bytes.len()
        || checksum(&bytes[..ep_len]) != 0
        || checksum(&bytes[16..31]) != 0
    {
        return None;
    }
    let table_length = u16::from_le_bytes([bytes[22], bytes[23]]);
    let table_address = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
    Some(SmbiosTableSpan {
        table_address: u64::from(table_address),
        table_length: usize::from(table_length),
    })
}

/// Extracts SMBIOS Type 1 `Product Name` (falling back to Type 2 `Baseboard Product`).
#[must_use]
pub fn extract_smbios_product_name(table: &[u8]) -> Option<String> {
    let mut offset = 0usize;
    let mut board_product = None;

    while offset + 4 <= table.len() {
        let struct_type = table[offset];
        let formatted_len = usize::from(table[offset + 1]);
        if formatted_len < 4 || offset + formatted_len > table.len() || struct_type == 127 {
            break;
        }
        let strings_start = offset + formatted_len;
        let (strings_end, next_offset) = find_strings_end(table, strings_start)?;
        let string_area = &table[strings_start..strings_end];

        if struct_type == 1 && formatted_len >= 8 {
            if let Some(product) = read_smbios_string(string_area, table[offset + 5]) {
                return Some(product);
            }
        } else if struct_type == 2 && formatted_len >= 8 && board_product.is_none() {
            board_product = read_smbios_string(string_area, table[offset + 5]);
        }

        offset = next_offset;
    }

    board_product
}

fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b))
}

fn find_strings_end(table: &[u8], start: usize) -> Option<(usize, usize)> {
    if start + 2 > table.len() {
        return None;
    }
    if table[start] == 0 {
        return (table[start + 1] == 0).then_some((start, start + 2));
    }
    let mut cursor = start;
    while cursor + 1 < table.len() {
        if table[cursor] == 0 && table[cursor + 1] == 0 {
            return Some((cursor + 1, cursor + 2));
        }
        cursor += 1;
    }
    None
}

fn read_smbios_string(string_area: &[u8], index: u8) -> Option<String> {
    if index == 0 {
        return None;
    }
    let mut current = 1u8;
    let mut start = 0usize;
    while start < string_area.len() {
        let rel_end = string_area[start..].iter().position(|&b| b == 0)?;
        let raw = &string_area[start..start + rel_end];
        if raw.is_empty() {
            return None;
        }
        if current == index {
            let decoded = String::from_utf8_lossy(raw);
            let trimmed = decoded.trim();
            return (!trimmed.is_empty()).then(|| String::from(trimmed));
        }
        current = current.checked_add(1)?;
        start += rel_end + 1;
    }
    None
}
