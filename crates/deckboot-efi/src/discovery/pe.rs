//! Minimal `no_std` PE32+ x86_64 EFI Application validator and UAPI UKI `.osrel` parser.

use alloc::string::String;

/// COFF machine type for x86_64 (`IMAGE_FILE_MACHINE_AMD64`).
pub const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;

/// Optional header magic for PE32+ (64-bit).
pub const PE32_PLUS_MAGIC: u16 = 0x020B;

/// PE subsystem for UEFI applications (`IMAGE_SUBSYSTEM_EFI_APPLICATION`).
pub const IMAGE_SUBSYSTEM_EFI_APPLICATION: u16 = 10;

/// Maximum `.osrel` payload size read from a UKI PE section.
pub const MAX_OSREL_BYTES: usize = 16 * 1024;

const DOS_HEADER_MIN_LEN: usize = 0x40;
const PE_SIGNATURE_LEN: usize = 4;
const COFF_HEADER_LEN: usize = 20;
const OPT_SUBSYSTEM_OFFSET: usize = 68;
const OPT_MIN_LEN_FOR_SUBSYSTEM: usize = OPT_SUBSYSTEM_OFFSET + 2;
const SECTION_HEADER_LEN: usize = 40;

/// Byte range of a PE section in the backing file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SectionSpan {
    pub offset: u32,
    pub length: u32,
}

/// Validated metadata extracted from a PE32+ x86_64 EFI Application header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PeHeaderInfo {
    /// Byte offset immediately past the PE section table.
    pub section_table_end: usize,
    /// Location of the UAPI UKI `.osrel` section, if present in the parsed header bytes.
    pub osrel_section: Option<SectionSpan>,
}

/// Reasons a candidate `.efi` file is rejected by PE32+ validation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PeError {
    TooShort,
    InvalidDosMagic,
    InvalidPeOffset,
    InvalidPeSignature,
    UnsupportedMachine(u16),
    InvalidOptionalHeaderSize(u16),
    UnsupportedOptionalMagic(u16),
    UnsupportedSubsystem(u16),
}

/// Validates that `bytes` starts with a well-formed PE32+ x86_64 UEFI Application header
/// and locates the `.osrel` section if the section table lies within `bytes`.
pub fn validate_efi_pe_header(bytes: &[u8]) -> Result<PeHeaderInfo, PeError> {
    if bytes.len() < DOS_HEADER_MIN_LEN {
        return Err(PeError::TooShort);
    }
    if &bytes[0..2] != b"MZ" {
        return Err(PeError::InvalidDosMagic);
    }

    let e_lfanew = read_u32_le(bytes, 0x3c).ok_or(PeError::TooShort)? as usize;
    let coff_offset = e_lfanew
        .checked_add(PE_SIGNATURE_LEN)
        .ok_or(PeError::InvalidPeOffset)?;
    let opt_offset = coff_offset
        .checked_add(COFF_HEADER_LEN)
        .ok_or(PeError::InvalidPeOffset)?;

    if e_lfanew < DOS_HEADER_MIN_LEN || opt_offset > bytes.len() {
        return Err(PeError::InvalidPeOffset);
    }

    if &bytes[e_lfanew..coff_offset] != b"PE\0\0" {
        return Err(PeError::InvalidPeSignature);
    }

    let machine = read_u16_le(bytes, coff_offset).ok_or(PeError::TooShort)?;
    if machine != IMAGE_FILE_MACHINE_AMD64 {
        return Err(PeError::UnsupportedMachine(machine));
    }

    let num_sections = usize::from(read_u16_le(bytes, coff_offset + 2).ok_or(PeError::TooShort)?);
    let opt_size = read_u16_le(bytes, coff_offset + 16).ok_or(PeError::TooShort)?;
    if usize::from(opt_size) < OPT_MIN_LEN_FOR_SUBSYSTEM {
        return Err(PeError::InvalidOptionalHeaderSize(opt_size));
    }

    let opt_min_end = opt_offset
        .checked_add(OPT_MIN_LEN_FOR_SUBSYSTEM)
        .ok_or(PeError::InvalidPeOffset)?;
    if opt_min_end > bytes.len() {
        return Err(PeError::TooShort);
    }

    let opt_magic = read_u16_le(bytes, opt_offset).ok_or(PeError::TooShort)?;
    if opt_magic != PE32_PLUS_MAGIC {
        return Err(PeError::UnsupportedOptionalMagic(opt_magic));
    }

    let subsystem =
        read_u16_le(bytes, opt_offset + OPT_SUBSYSTEM_OFFSET).ok_or(PeError::TooShort)?;
    if subsystem != IMAGE_SUBSYSTEM_EFI_APPLICATION {
        return Err(PeError::UnsupportedSubsystem(subsystem));
    }

    let section_table_offset = opt_offset
        .checked_add(usize::from(opt_size))
        .ok_or(PeError::InvalidPeOffset)?;
    let section_table_len = num_sections
        .checked_mul(SECTION_HEADER_LEN)
        .ok_or(PeError::InvalidPeOffset)?;
    let section_table_end = section_table_offset
        .checked_add(section_table_len)
        .ok_or(PeError::InvalidPeOffset)?;

    let mut osrel_section = None;
    for sec_idx in 0..num_sections {
        let Some(entry_start) = section_table_offset.checked_add(sec_idx * SECTION_HEADER_LEN)
        else {
            break;
        };
        let Some(entry_end) = entry_start.checked_add(SECTION_HEADER_LEN) else {
            break;
        };
        if entry_end > bytes.len() {
            break;
        }
        if &bytes[entry_start..entry_start + 8] == b".osrel\0\0" {
            let virtual_size = read_u32_le(bytes, entry_start + 8).unwrap_or(0);
            let raw_size = read_u32_le(bytes, entry_start + 16).unwrap_or(0);
            let raw_ptr = read_u32_le(bytes, entry_start + 20).unwrap_or(0);
            let effective_len = if virtual_size > 0 {
                virtual_size.min(raw_size)
            } else {
                raw_size
            };
            if raw_ptr > 0 && effective_len > 0 {
                osrel_section = Some(SectionSpan {
                    offset: raw_ptr,
                    length: effective_len,
                });
            }
            break;
        }
    }

    Ok(PeHeaderInfo {
        section_table_end,
        osrel_section,
    })
}

/// Fields extracted from a UAPI UKI `.osrel` (`os-release`) section.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OsReleaseInfo {
    pub pretty_name: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub id: Option<String>,
}

impl OsReleaseInfo {
    /// Returns the preferred human-readable OS label (`PRETTY_NAME`, falling back to `NAME`).
    #[must_use]
    pub fn display_label(&self) -> Option<String> {
        self.pretty_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.name.as_deref().filter(|s| !s.is_empty()))
            .map(String::from)
    }
}

/// Parses an `os-release` payload from a UKI `.osrel` PE section without panicking on
/// arbitrary or zero-padded bytes.
#[must_use]
pub fn parse_os_release(raw: &[u8]) -> OsReleaseInfo {
    let trimmed_nul = match raw.iter().position(|&b| b == 0) {
        Some(pos) => &raw[..pos],
        None => raw,
    };
    let Ok(text) = core::str::from_utf8(trimmed_nul) else {
        return OsReleaseInfo::default();
    };

    let mut info = OsReleaseInfo::default();
    let mut version_id: Option<String> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = unquote_os_release_value(val.trim());
        if value.is_empty() {
            continue;
        }
        match key {
            "PRETTY_NAME" => info.pretty_name = Some(value),
            "NAME" => info.name = Some(value),
            "VERSION" => info.version = Some(value),
            "VERSION_ID" => version_id = Some(value),
            "ID" => info.id = Some(value),
            _ => {}
        }
    }

    if info.version.is_none() {
        info.version = version_id;
    }

    info
}

fn unquote_os_release_value(raw: &str) -> String {
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"' {
        let inner = &raw[1..raw.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                if let Some(escaped) = chars.next() {
                    out.push(escaped);
                }
            } else if !ch.is_control() {
                out.push(ch);
            }
        }
        return String::from(out.trim());
    }
    if bytes.len() >= 2 && bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'' {
        let inner = &raw[1..raw.len() - 1];
        return inner.trim().chars().filter(|c| !c.is_control()).collect();
    }
    raw.trim().chars().filter(|c| !c.is_control()).collect()
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}
