//! Pure `no_std` UEFI `EFI_LOAD_OPTION`, NVRAM boot variable, and Ephemeral Boot Slot codecs.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Canonical string form of `EFI_GLOBAL_VARIABLE` GUID (`8be4df61-93ca-11d2-aa0d-00e098032b8c`).
pub const EFI_GLOBAL_VARIABLE_GUID_STR: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";

/// UEFI mixed-endian 16-byte representation of `EFI_GLOBAL_VARIABLE`.
pub const EFI_GLOBAL_VARIABLE_GUID: [u8; 16] = [
    0x61, 0xdf, 0xe4, 0x8b, 0xca, 0x93, 0xd2, 0x11, 0xaa, 0x0d, 0x00, 0xe0, 0x98, 0x03, 0x2b, 0x8c,
];

/// Standard UEFI variable attribute bit: `EFI_VARIABLE_NON_VOLATILE`.
pub const EFI_VARIABLE_NON_VOLATILE: u32 = 0x0000_0001;

/// Standard UEFI variable attribute bit: `EFI_VARIABLE_BOOTSERVICE_ACCESS`.
pub const EFI_VARIABLE_BOOTSERVICE_ACCESS: u32 = 0x0000_0002;

/// Standard UEFI variable attribute bit: `EFI_VARIABLE_RUNTIME_ACCESS`.
pub const EFI_VARIABLE_RUNTIME_ACCESS: u32 = 0x0000_0004;

/// Strictly volatile Boot Services + Runtime Access attributes (`0x0000_0006`, zero NVRAM flash wear).
pub const EFI_VARIABLE_VOLATILE_BS_RT: u32 =
    EFI_VARIABLE_BOOTSERVICE_ACCESS | EFI_VARIABLE_RUNTIME_ACCESS;

/// Persistent NVRAM attributes (`NV | BS | RT = 0x0000_0007`) for standard `BootXXXX`/`BootNext`/`OsIndications`.
pub const EFI_VARIABLE_NV_BS_RT: u32 =
    EFI_VARIABLE_NON_VOLATILE | EFI_VARIABLE_BOOTSERVICE_ACCESS | EFI_VARIABLE_RUNTIME_ACCESS;

/// `EFI_OS_INDICATIONS_BOOT_TO_FW_UI` (bit 0) for rebooting directly into BIOS/UEFI Setup.
pub const EFI_OS_INDICATIONS_BOOT_TO_FW_UI: u64 = 0x0000_0000_0000_0001;

/// UEFI `LOAD_OPTION_ACTIVE` flag (`EFI_LOAD_OPTION.Attributes`).
pub const LOAD_OPTION_ACTIVE: u32 = 0x0000_0001;

/// Canonical description string for DeckBoot's single exclusive Ephemeral Boot Slot (ADR-0005).
pub const EPHEMERAL_BOOT_DESCRIPTION: &str = "DeckBoot-Temp";

/// Deterministic `OptionalData` magic signature tagging DeckBoot's Ephemeral Boot Slot (`#6`, `#9`, `#11`).
pub const EPHEMERAL_BOOT_MAGIC: &[u8] = b"DKBT_EPHEMERAL\0\x01";

const DEVICE_TYPE_MEDIA: u8 = 0x04;
const DEVICE_TYPE_END: u8 = 0x7F;
const SUBTYPE_MEDIA_HARD_DRIVE: u8 = 0x01;
const SUBTYPE_MEDIA_FILE_PATH: u8 = 0x04;
const SUBTYPE_END_ENTIRE: u8 = 0xFF;
const HARD_DRIVE_NODE_MIN_LEN: usize = 42;
const PARTITION_FORMAT_GPT: u8 = 0x02;
const SIGNATURE_TYPE_GUID: u8 = 0x02;
const END_ENTIRE_NODE: [u8; 4] = [DEVICE_TYPE_END, SUBTYPE_END_ENTIRE, 0x04, 0x00];

/// Errors returned when encoding or decoding UEFI boot variables and `EFI_LOAD_OPTION` blobs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LoadOptionError {
    /// Input buffer ended before required fixed-size header or scalar bytes.
    Truncated,
    /// UTF-16LE description was missing a NUL terminator or contained an interior NUL.
    InvalidDescription,
    /// `FilePathListLength` exceeded the remaining buffer length.
    FilePathOutOfBounds,
    /// `FilePathList` exceeded `u16::MAX` bytes.
    FilePathTooLong,
    /// Scalar/array variable byte length did not match UEFI wire format.
    InvalidLength,
}

/// Standard UEFI `EFI_LOAD_OPTION` (UEFI Spec §3.1.3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EfiLoadOption {
    pub attributes: u32,
    pub description: String,
    pub file_path_list: Vec<u8>,
    pub optional_data: Vec<u8>,
}

impl EfiLoadOption {
    /// Constructs an active (`LOAD_OPTION_ACTIVE`) `EFI_LOAD_OPTION`.
    #[must_use]
    pub fn new_active(
        description: impl Into<String>,
        file_path_list: Vec<u8>,
        optional_data: Vec<u8>,
    ) -> Self {
        Self {
            attributes: LOAD_OPTION_ACTIVE,
            description: description.into(),
            file_path_list,
            optional_data,
        }
    }

    /// Constructs DeckBoot's single exclusive Ephemeral Boot Slot `EFI_LOAD_OPTION` (ADR-0005).
    #[must_use]
    pub fn new_ephemeral(file_path_list: Vec<u8>) -> Self {
        Self::new_active(
            EPHEMERAL_BOOT_DESCRIPTION,
            file_path_list,
            EPHEMERAL_BOOT_MAGIC.to_vec(),
        )
    }

    /// An active normal boot option, excluding applications and reserved categories (UEFI §3.1.3).
    #[must_use]
    pub const fn is_active_boot(&self) -> bool {
        const LOAD_OPTION_CATEGORY: u32 = 0x0000_1f00;
        self.attributes & (LOAD_OPTION_ACTIVE | LOAD_OPTION_CATEGORY) == LOAD_OPTION_ACTIVE
    }

    /// Returns `true` strictly when both `description` and `optional_data` match DeckBoot's
    /// exclusive Ephemeral Boot Slot contract so third-party / Insyde entries are never touched.
    #[must_use]
    pub fn is_ephemeral(&self) -> bool {
        self.is_active_boot()
            && self.description == EPHEMERAL_BOOT_DESCRIPTION
            && self.optional_data.as_slice() == EPHEMERAL_BOOT_MAGIC
    }

    /// Encodes this load option to UEFI §3.1.3 wire format.
    pub fn encode(&self) -> Result<Vec<u8>, LoadOptionError> {
        if self.description.contains('\0') {
            return Err(LoadOptionError::InvalidDescription);
        }
        let fp_len = u16::try_from(self.file_path_list.len())
            .map_err(|_| LoadOptionError::FilePathTooLong)?;

        let desc_bytes = encode_utf16le_nul(&self.description);
        let mut out = Vec::with_capacity(
            6 + desc_bytes.len() + self.file_path_list.len() + self.optional_data.len(),
        );
        out.extend_from_slice(&self.attributes.to_le_bytes());
        out.extend_from_slice(&fp_len.to_le_bytes());
        out.extend_from_slice(&desc_bytes);
        out.extend_from_slice(&self.file_path_list);
        out.extend_from_slice(&self.optional_data);
        Ok(out)
    }

    /// Decodes a UEFI §3.1.3 `EFI_LOAD_OPTION` byte blob.
    pub fn decode(bytes: &[u8]) -> Result<Self, LoadOptionError> {
        if bytes.len() < 6 {
            return Err(LoadOptionError::Truncated);
        }
        let attributes = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let fp_len = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));

        let rest = &bytes[6..];
        let mut units = Vec::new();
        let mut idx = 0usize;
        let mut found_nul = false;
        while idx + 2 <= rest.len() {
            let unit = u16::from_le_bytes([rest[idx], rest[idx + 1]]);
            idx += 2;
            if unit == 0 {
                found_nul = true;
                break;
            }
            units.push(unit);
        }
        if !found_nul {
            return Err(LoadOptionError::InvalidDescription);
        }

        let description: String = char::decode_utf16(units)
            .collect::<Result<String, _>>()
            .map_err(|_| LoadOptionError::InvalidDescription)?;

        let after_desc = &rest[idx..];
        if fp_len > after_desc.len() {
            return Err(LoadOptionError::FilePathOutOfBounds);
        }
        let file_path_list = after_desc[..fp_len].to_vec();
        let optional_data = after_desc[fp_len..].to_vec();

        Ok(Self {
            attributes,
            description,
            file_path_list,
            optional_data,
        })
    }
}

/// Encodes a Rust UTF-8 string as NUL-terminated UTF-16LE bytes (UEFI wire encoding).
#[must_use]
pub fn encode_utf16le_nul(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((s.len() + 1) * 2);
    for unit in s.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Decodes a NUL-terminated UTF-16LE byte slice (allowing an optional single trailing NUL).
#[must_use]
pub fn decode_utf16le_nul(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 2 || !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for &chunk in bytes.as_chunks::<2>().0 {
        let unit = u16::from_le_bytes(chunk);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .ok()
}

/// Encodes a `BootOrder` slice (`[u16]`) to UEFI little-endian wire bytes.
#[must_use]
pub fn encode_boot_order(order: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(order.len() * 2);
    for &entry in order {
        out.extend_from_slice(&entry.to_le_bytes());
    }
    out
}

/// Decodes a UEFI `BootOrder` byte slice into boot option numbers (`u16`).
pub fn decode_boot_order(bytes: &[u8]) -> Result<Vec<u16>, LoadOptionError> {
    if !bytes.len().is_multiple_of(2) {
        return Err(LoadOptionError::InvalidLength);
    }
    Ok(bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&chunk| u16::from_le_bytes(chunk))
        .collect())
}

/// Encodes a `BootNext` value (`u16`) to UEFI little-endian wire bytes.
#[must_use]
pub const fn encode_boot_next(boot_num: u16) -> [u8; 2] {
    boot_num.to_le_bytes()
}

/// Decodes a UEFI `BootNext` 2-byte little-endian payload.
pub fn decode_boot_next(bytes: &[u8]) -> Result<u16, LoadOptionError> {
    if bytes.len() != 2 {
        return Err(LoadOptionError::InvalidLength);
    }
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// Formats a UEFI `BootXXXX` variable name with 4 uppercase hex digits (e.g. `Boot0080`).
#[must_use]
pub fn format_boot_var_name(boot_num: u16) -> String {
    format!("Boot{boot_num:04X}")
}

/// Parses a `BootXXXX` variable name (exact `"Boot"` prefix + 4 uppercase ASCII hex digits) into its `u16` slot number.
#[must_use]
pub fn parse_boot_var_name(name: &str) -> Option<u16> {
    let hex = name.strip_prefix("Boot")?;
    if hex.len() != 4
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'A'..=b'F'))
    {
        return None;
    }
    u16::from_str_radix(hex, 16).ok()
}

/// Returns `true` when `OsIndicationsSupported` advertises bit 0 (`EFI_OS_INDICATIONS_BOOT_TO_FW_UI`).
#[must_use]
pub const fn os_indications_supports_boot_to_fw_ui(supported: u64) -> bool {
    (supported & EFI_OS_INDICATIONS_BOOT_TO_FW_UI) != 0
}

/// Sets bit 0 (`EFI_OS_INDICATIONS_BOOT_TO_FW_UI`) while preserving any existing `OsIndications` bits.
#[must_use]
pub const fn os_indications_with_boot_to_fw_ui(current: u64) -> u64 {
    current | EFI_OS_INDICATIONS_BOOT_TO_FW_UI
}

/// Encodes a `u64` scalar (such as `OsIndications` or `LoaderFeatures`) to little-endian wire bytes.
#[must_use]
pub const fn encode_u64_le(value: u64) -> [u8; 8] {
    value.to_le_bytes()
}

/// Decodes an 8-byte little-endian `u64` UEFI variable value.
pub fn decode_u64_le(bytes: &[u8]) -> Result<u64, LoadOptionError> {
    let arr: [u8; 8] = bytes
        .try_into()
        .map_err(|_| LoadOptionError::InvalidLength)?;
    Ok(u64::from_le_bytes(arr))
}

/// Selects the single exclusive `BootXXXX` slot number for DeckBoot's Ephemeral Boot Slot.
///
/// `existing_entries` lists `(boot_num, is_ephemeral)` for all currently present `BootXXXX` entries.
/// - If any DeckBoot ephemeral slot already exists, reuses the lowest-numbered existing ephemeral slot.
/// - Otherwise picks the lowest unused slot preferring `0x0080..=0x00FF`, then `0x0100..=0x0FFF`,
///   then `0x0000..=0x007F`, then `0x1000..=0x1FFF`, then `0x3000..=0xFFFF` — strictly skipping
///   Insyde's firmware-managed `0x2000..=0x2FFF` range (e.g. `Boot2001`..`Boot2003`).
#[must_use]
pub fn choose_ephemeral_boot_slot(existing_entries: &[(u16, bool)]) -> Option<u16> {
    if let Some(reused) = existing_entries
        .iter()
        .filter(|&&(slot, is_eph)| is_eph && !(0x2000..=0x2fff).contains(&slot))
        .map(|&(num, _)| num)
        .min()
    {
        return Some(reused);
    }

    let is_occupied = |candidate: u16| existing_entries.iter().any(|&(n, _)| n == candidate);
    let ranges = [
        0x0080u16..=0x00FF,
        0x0100u16..=0x0FFF,
        0x0000u16..=0x007F,
        0x1000u16..=0x1FFF,
        0x3000u16..=0xFFFF,
    ];
    for range in ranges {
        for candidate in range {
            if !is_occupied(candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Appends a `MEDIA_FILE_PATH` node for `uefi_file_path` onto packed `partition_device_path` bytes
/// and terminates the resulting packed `EFI_DEVICE_PATH_PROTOCOL` with `END_ENTIRE`.
///
/// Pure `no_std` builder usable on both host tests and privileged helpers (`#9`/`#11`).
pub fn append_file_path_node_bytes(
    partition_device_path: &[u8],
    uefi_file_path: &str,
) -> Result<Vec<u8>, LoadOptionError> {
    if partition_device_path.len() < 4 || uefi_file_path.contains('\0') {
        return Err(LoadOptionError::InvalidLength);
    }

    // Walk partition_device_path up to END_ENTIRE and validate every node header.
    let mut prefix_end = None;
    let mut offset = 0usize;
    while offset + 4 <= partition_device_path.len() {
        let dev_type = partition_device_path[offset];
        let sub_type = partition_device_path[offset + 1];
        let node_len = usize::from(u16::from_le_bytes([
            partition_device_path[offset + 2],
            partition_device_path[offset + 3],
        ]));
        if node_len < 4 {
            return Err(LoadOptionError::InvalidLength);
        }
        let Some(node_end) = offset.checked_add(node_len) else {
            return Err(LoadOptionError::InvalidLength);
        };
        if node_end > partition_device_path.len() {
            return Err(LoadOptionError::Truncated);
        }
        if dev_type == DEVICE_TYPE_END {
            if sub_type != SUBTYPE_END_ENTIRE
                || node_len != 4
                || node_end != partition_device_path.len()
            {
                return Err(LoadOptionError::InvalidLength);
            }
            prefix_end = Some(offset);
            break;
        }
        offset = node_end;
    }

    let prefix_len = prefix_end.ok_or(LoadOptionError::Truncated)?;
    let normalized = normalize_uefi_file_path(uefi_file_path);
    let path_utf16 = encode_utf16le_nul(&normalized);
    let fp_node_len = u16::try_from(4usize.saturating_add(path_utf16.len()))
        .map_err(|_| LoadOptionError::FilePathTooLong)?;

    let mut out = Vec::with_capacity(prefix_len + usize::from(fp_node_len) + END_ENTIRE_NODE.len());
    out.extend_from_slice(&partition_device_path[..prefix_len]);
    out.push(DEVICE_TYPE_MEDIA);
    out.push(SUBTYPE_MEDIA_FILE_PATH);
    out.extend_from_slice(&fp_node_len.to_le_bytes());
    out.extend_from_slice(&path_utf16);
    out.extend_from_slice(&END_ENTIRE_NODE);
    Ok(out)
}

/// Extracts the GPT unique partition GUID (UEFI mixed-endian 16 bytes) and concatenated
/// normalized UEFI file path from a packed `EFI_LOAD_OPTION.FilePathList` byte slice.
#[must_use]
pub fn extract_load_option_gpt_uuid_and_path(
    file_path_list: &[u8],
) -> (Option<[u8; 16]>, Option<String>) {
    let mut gpt_uuid = None;
    let mut joined_path = String::new();
    let mut offset = 0usize;

    let mut seen_hd = false;
    loop {
        let Some(header) = file_path_list.get(offset..offset + 4) else {
            return (None, None);
        };
        let len = usize::from(u16::from_le_bytes([header[2], header[3]]));
        let Some(node) = file_path_list
            .get(offset..offset + len)
            .filter(|n| n.len() >= 4)
        else {
            return (None, None);
        };
        offset += len;
        match (header[0], header[1]) {
            (DEVICE_TYPE_END, SUBTYPE_END_ENTIRE) if len == 4 && offset == file_path_list.len() => {
                break;
            }
            (DEVICE_TYPE_END, _) => return (None, None),
            (DEVICE_TYPE_MEDIA, SUBTYPE_MEDIA_HARD_DRIVE) => {
                if seen_hd || len != HARD_DRIVE_NODE_MIN_LEN || !joined_path.is_empty() {
                    return (None, None);
                }
                seen_hd = true;
                let mut sig = [0u8; 16];
                sig.copy_from_slice(&node[24..40]);
                if node[40] == PARTITION_FORMAT_GPT
                    && node[41] == SIGNATURE_TYPE_GUID
                    && sig != [0; 16]
                {
                    gpt_uuid = Some(sig);
                }
            }
            (DEVICE_TYPE_MEDIA, SUBTYPE_MEDIA_FILE_PATH) => {
                let payload = &node[4..];
                let Some(segment) = decode_utf16le_nul(payload) else {
                    return (None, None);
                };
                if segment.is_empty() || encode_utf16le_nul(&segment) != payload {
                    return (None, None);
                }
                for part in segment.split(['\\', '/']) {
                    if part == ".." {
                        return (None, None);
                    }
                    if !part.is_empty() && part != "." {
                        joined_path.push('\\');
                        joined_path.push_str(part);
                    }
                }
            }
            _ if seen_hd || !joined_path.is_empty() => return (None, None),
            _ => {}
        }
    }
    let path = if joined_path.is_empty() {
        None
    } else {
        Some(joined_path)
    };
    (gpt_uuid, path)
}

fn normalize_uefi_file_path(raw: &str) -> String {
    let mut out = String::new();
    for segment in raw.split(['\\', '/']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        out.push('\\');
        out.push_str(segment);
    }
    if out.is_empty() {
        out.push('\\');
    }
    out
}
