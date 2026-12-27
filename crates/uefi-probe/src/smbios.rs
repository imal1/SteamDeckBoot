use alloc::string::String;

/// SMBIOS specification version parsed from the entry point table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmbiosSpecVersion {
    V21 { major: u8, minor: u8 },
    V30 { major: u8, minor: u8, docrev: u8 },
}

/// Parsed SMBIOS entry point pointing to the raw structure table in physical memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmbiosEntryPoint {
    pub spec: SmbiosSpecVersion,
    pub table_address: u64,
    pub table_length: usize,
}

/// Errors encountered when validating an SMBIOS entry point header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmbiosError {
    Truncated,
    InvalidAnchor,
    InvalidLength,
    InvalidChecksum,
}

/// Extracted SMBIOS Type 1 (System Information) and Type 2 (Baseboard Information) fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SmbiosSystemInfo {
    pub manufacturer: Option<String>,
    pub product_name: Option<String>,
    pub version: Option<String>,
    pub board_manufacturer: Option<String>,
    pub board_product: Option<String>,
}

/// Coarse hardware profile derived from SMBIOS strings for Milestone 0 orientation tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareProfileHint {
    SteamDeckLcd,
    SteamDeckOled,
    Qemu,
    Unknown,
}

impl HardwareProfileHint {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SteamDeckLcd => "Steam Deck LCD (Jupiter)",
            Self::SteamDeckOled => "Steam Deck OLED (Galileo)",
            Self::Qemu => "QEMU Virtual Machine",
            Self::Unknown => "Generic / Unknown UEFI Platform",
        }
    }
}

/// Parses an SMBIOS 3.0 (64-bit) Entry Point structure (`_SM3_`).
pub fn parse_entry_point_30(bytes: &[u8]) -> Result<SmbiosEntryPoint, SmbiosError> {
    if bytes.len() < 24 {
        return Err(SmbiosError::Truncated);
    }
    if &bytes[0..5] != b"_SM3_" {
        return Err(SmbiosError::InvalidAnchor);
    }
    let ep_len = usize::from(bytes[6]);
    if ep_len < 24 || ep_len > bytes.len() {
        return Err(SmbiosError::InvalidLength);
    }
    if checksum(&bytes[..ep_len]) != 0 {
        return Err(SmbiosError::InvalidChecksum);
    }

    let table_max_size = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    let table_address = u64::from_le_bytes([
        bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
    ]);

    Ok(SmbiosEntryPoint {
        spec: SmbiosSpecVersion::V30 {
            major: bytes[7],
            minor: bytes[8],
            docrev: bytes[9],
        },
        table_address,
        table_length: table_max_size as usize,
    })
}

/// Parses an SMBIOS 2.1 (32-bit) Entry Point structure (`_SM_`).
pub fn parse_entry_point_21(bytes: &[u8]) -> Result<SmbiosEntryPoint, SmbiosError> {
    if bytes.len() < 31 {
        return Err(SmbiosError::Truncated);
    }
    if &bytes[0..4] != b"_SM_" {
        return Err(SmbiosError::InvalidAnchor);
    }
    let ep_len = usize::from(bytes[5]);
    if ep_len < 31 || ep_len > bytes.len() {
        return Err(SmbiosError::InvalidLength);
    }
    if &bytes[16..21] != b"_DMI_" {
        return Err(SmbiosError::InvalidAnchor);
    }
    if checksum(&bytes[..ep_len]) != 0 || checksum(&bytes[16..31]) != 0 {
        return Err(SmbiosError::InvalidChecksum);
    }

    let table_length = u16::from_le_bytes([bytes[22], bytes[23]]);
    let table_address = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);

    Ok(SmbiosEntryPoint {
        spec: SmbiosSpecVersion::V21 {
            major: bytes[6],
            minor: bytes[7],
        },
        table_address: u64::from(table_address),
        table_length: usize::from(table_length),
    })
}

/// Walks an SMBIOS Structure Table slice and extracts Type 1 and Type 2 identifying strings.
#[must_use]
pub fn parse_system_info(table: &[u8]) -> SmbiosSystemInfo {
    let mut info = SmbiosSystemInfo::default();
    let mut offset = 0usize;

    while offset + 4 <= table.len() {
        let struct_type = table[offset];
        let formatted_len = usize::from(table[offset + 1]);
        if formatted_len < 4 || offset + formatted_len > table.len() {
            break;
        }
        if struct_type == 127 {
            break;
        }

        let strings_start = offset + formatted_len;
        let Some((strings_end, next_offset)) = find_strings_end(table, strings_start) else {
            break;
        };
        let string_area = &table[strings_start..strings_end];

        if struct_type == 1 && formatted_len >= 8 && info.manufacturer.is_none() {
            info.manufacturer = read_smbios_string(string_area, table[offset + 4]);
            info.product_name = read_smbios_string(string_area, table[offset + 5]);
            info.version = read_smbios_string(string_area, table[offset + 6]);
        } else if struct_type == 2 && formatted_len >= 8 && info.board_product.is_none() {
            info.board_manufacturer = read_smbios_string(string_area, table[offset + 4]);
            info.board_product = read_smbios_string(string_area, table[offset + 5]);
        }

        offset = next_offset;
    }

    info
}

/// Classifies the hardware profile from extracted SMBIOS system/baseboard strings.
#[must_use]
pub fn classify_hardware_profile(info: &SmbiosSystemInfo) -> HardwareProfileHint {
    let manufacturer = info.manufacturer.as_deref().unwrap_or("");
    let product = info.product_name.as_deref().unwrap_or("");
    let board = info.board_product.as_deref().unwrap_or("");

    if contains_ascii_case_insensitive(manufacturer, "valve") {
        if contains_ascii_case_insensitive(product, "galileo")
            || contains_ascii_case_insensitive(board, "galileo")
        {
            return HardwareProfileHint::SteamDeckOled;
        }
        if contains_ascii_case_insensitive(product, "jupiter")
            || contains_ascii_case_insensitive(board, "jupiter")
        {
            return HardwareProfileHint::SteamDeckLcd;
        }
    }

    if contains_ascii_case_insensitive(manufacturer, "qemu")
        || contains_ascii_case_insensitive(product, "qemu")
    {
        return HardwareProfileHint::Qemu;
    }

    HardwareProfileHint::Unknown
}

fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b))
}

fn find_strings_end(table: &[u8], start: usize) -> Option<(usize, usize)> {
    if start + 2 > table.len() {
        return None;
    }
    if table[start] == 0 {
        if table[start + 1] == 0 {
            return Some((start, start + 2));
        }
        return None;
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
            return if trimmed.is_empty() {
                None
            } else {
                Some(String::from(trimmed))
            };
        }
        current = current.checked_add(1)?;
        start += rel_end + 1;
    }
    None
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}
