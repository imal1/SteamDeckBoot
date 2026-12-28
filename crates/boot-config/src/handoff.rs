//! Pure `no_std` Volatile Boot Handoff Metadata codecs (UAPI Boot Loader Interface +
//! DeckBoot independent provenance namespace, ADR-0005).
//!
//! Every variable produced by this module carries strictly
//! `EFI_VARIABLE_BOOTSERVICE_ACCESS | EFI_VARIABLE_RUNTIME_ACCESS` (`0x0000_0006`) and
//! **NEVER** sets `EFI_VARIABLE_NON_VOLATILE`, guaranteeing zero NVRAM flash wear.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::PRODUCT_NAME;
use crate::boot_option::{
    EFI_VARIABLE_NON_VOLATILE, EFI_VARIABLE_VOLATILE_BS_RT, decode_u64_le, decode_utf16le_nul,
    encode_u64_le, encode_utf16le_nul,
};

/// UAPI Boot Loader Interface Vendor GUID string (`4a67b082-0a4c-41cf-b6c7-440b29bb8c4f`).
pub const UAPI_LOADER_VENDOR_GUID_STR: &str = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";

/// UAPI Boot Loader Interface Vendor GUID in UEFI mixed-endian 16-byte wire format.
pub const UAPI_LOADER_VENDOR_GUID: [u8; 16] = [
    0x82, 0xb0, 0x67, 0x4a, 0x4c, 0x0a, 0xcf, 0x41, 0xb6, 0xc7, 0x44, 0x0b, 0x29, 0xbb, 0x8c, 0x4f,
];

/// DeckBoot independent Volatile Boot Handoff Metadata Vendor GUID string (RFC 4122 v4).
///
/// Shared contract across `deckboot-efi` (`#6`), `deckboot-helper` (`#9`/`#11`), and `deckboot-ui` (`#12`)
/// so host tools reliably identify DeckBoot-originated sessions even when SteamOS GRUB overwrites
/// standard UAPI `LoaderInfo` / `LoaderDevicePartUUID` (ADR-0005).
pub const DECKBOOT_HANDOFF_VENDOR_GUID_STR: &str = "6d4b3c2a-9f1e-4b7d-8a3c-5e2d1c0b9a84";

/// DeckBoot independent Volatile Boot Handoff Metadata Vendor GUID in UEFI mixed-endian bytes.
pub const DECKBOOT_HANDOFF_VENDOR_GUID: [u8; 16] = [
    0x2a, 0x3c, 0x4b, 0x6d, 0x1e, 0x9f, 0x7d, 0x4b, 0x8a, 0x3c, 0x5e, 0x2d, 0x1c, 0x0b, 0x9a, 0x84,
];

// UAPI Boot Loader Interface variable names
pub const UAPI_VAR_LOADER_INFO: &str = "LoaderInfo";
pub const UAPI_VAR_LOADER_TIME_INIT_USEC: &str = "LoaderTimeInitUSec";
pub const UAPI_VAR_LOADER_TIME_EXEC_USEC: &str = "LoaderTimeExecUSec";
pub const UAPI_VAR_LOADER_DEVICE_PART_UUID: &str = "LoaderDevicePartUUID";
pub const UAPI_VAR_LOADER_FEATURES: &str = "LoaderFeatures";

// DeckBoot independent namespace variable names
pub const DECKBOOT_VAR_VERSION: &str = "DeckBootVersion";
pub const DECKBOOT_VAR_SOURCE: &str = "DeckBootSource";
pub const DECKBOOT_VAR_TARGET_ID: &str = "DeckBootTargetId";
pub const DECKBOOT_VAR_TARGET_PART_UUID: &str = "DeckBootTargetPartUUID";
pub const DECKBOOT_VAR_DEVICE_PART_UUID: &str = "DeckBootDevicePartUUID";
pub const DECKBOOT_VAR_TIME_INIT_USEC: &str = "DeckBootTimeInitUSec";
pub const DECKBOOT_VAR_TIME_EXEC_USEC: &str = "DeckBootTimeExecUSec";

/// Attribute validation failure when enforcing strictly volatile handoff writes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HandoffAttrError {
    /// Attempted to include `EFI_VARIABLE_NON_VOLATILE` on a handoff variable.
    NonVolatileForbidden,
    /// Missing `EFI_VARIABLE_BOOTSERVICE_ACCESS | EFI_VARIABLE_RUNTIME_ACCESS`.
    MissingBootOrRuntimeAccess,
}

/// Hard invariant guard verifying that a handoff variable carries strictly volatile BS|RT attributes.
pub const fn assert_volatile_only_attrs(attrs: u32) -> Result<(), HandoffAttrError> {
    if (attrs & EFI_VARIABLE_NON_VOLATILE) != 0 {
        return Err(HandoffAttrError::NonVolatileForbidden);
    }
    if (attrs & EFI_VARIABLE_VOLATILE_BS_RT) != EFI_VARIABLE_VOLATILE_BS_RT {
        return Err(HandoffAttrError::MissingBootOrRuntimeAccess);
    }
    Ok(())
}

/// Boot path recorded in `DeckBootSource`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HandoffSource {
    Chainload,
    BootNext,
}

impl HandoffSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chainload => "chainload",
            Self::BootNext => "bootnext",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "chainload" => Some(Self::Chainload),
            "bootnext" => Some(Self::BootNext),
            _ => None,
        }
    }
}

/// Vendor namespace for a volatile handoff EFI variable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HandoffVendor {
    UapiLoader,
    DeckBoot,
}

impl HandoffVendor {
    #[must_use]
    pub const fn guid_bytes(self) -> [u8; 16] {
        match self {
            Self::UapiLoader => UAPI_LOADER_VENDOR_GUID,
            Self::DeckBoot => DECKBOOT_HANDOFF_VENDOR_GUID,
        }
    }

    #[must_use]
    pub const fn guid_str(self) -> &'static str {
        match self {
            Self::UapiLoader => UAPI_LOADER_VENDOR_GUID_STR,
            Self::DeckBoot => DECKBOOT_HANDOFF_VENDOR_GUID_STR,
        }
    }
}

/// High-level Boot Handoff Metadata payload prepared right before OS control handoff.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BootHandoffPayload {
    /// DeckBoot version string (e.g. `"0.1.0"`).
    pub version: String,
    /// Boot path used (`chainload` or `bootnext`).
    pub source: HandoffSource,
    /// Host ESP GPT partition UUID (lowercase hyphenated if present).
    pub loader_device_part_uuid: Option<String>,
    /// Canonical discovered Boot Target identifier.
    pub target_id: String,
    /// Target GPT partition UUID (lowercase hyphenated if present).
    pub target_part_uuid: Option<String>,
    /// Boot Manager initialization timestamp in microseconds.
    pub time_init_usec: u64,
    /// Boot execution handoff timestamp in microseconds.
    pub time_exec_usec: u64,
    /// UAPI `LoaderFeatures` bitmask (`0` unless specific systemd-boot NVRAM flags are supported).
    pub loader_features: u64,
}

/// Concrete encoded volatile EFI variable ready to write via UEFI Runtime Services.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolatileEfiVar {
    pub vendor: HandoffVendor,
    pub name: &'static str,
    pub attributes: u32,
    pub data: Vec<u8>,
}

impl VolatileEfiVar {
    fn new_utf16(vendor: HandoffVendor, name: &'static str, value: &str) -> Self {
        Self {
            vendor,
            name,
            attributes: EFI_VARIABLE_VOLATILE_BS_RT,
            data: encode_utf16le_nul(value),
        }
    }

    fn new_u64_le(vendor: HandoffVendor, name: &'static str, value: u64) -> Self {
        Self {
            vendor,
            name,
            attributes: EFI_VARIABLE_VOLATILE_BS_RT,
            data: encode_u64_le(value).to_vec(),
        }
    }

    /// Returns `true` iff attributes are strictly `BS | RT` with zero `NON_VOLATILE` bit.
    #[must_use]
    pub const fn is_strictly_volatile(&self) -> bool {
        self.attributes == EFI_VARIABLE_VOLATILE_BS_RT
            && (self.attributes & EFI_VARIABLE_NON_VOLATILE) == 0
    }
}

/// Builds the complete set of UAPI Boot Loader Interface + DeckBoot independent volatile
/// EFI variables for the given [`BootHandoffPayload`].
#[must_use]
pub fn build_handoff_variables(payload: &BootHandoffPayload) -> Vec<VolatileEfiVar> {
    let loader_info = format!("{PRODUCT_NAME} {}", payload.version);
    let init_str = format!("{}", payload.time_init_usec);
    let exec_str = format!("{}", payload.time_exec_usec);
    let loader_uuid = normalized_non_empty_uuid(payload.loader_device_part_uuid.as_deref());
    let target_uuid = normalized_non_empty_uuid(payload.target_part_uuid.as_deref());

    let mut vars = Vec::with_capacity(12);

    // 1. UAPI Boot Loader Interface volatile variables
    vars.push(VolatileEfiVar::new_utf16(
        HandoffVendor::UapiLoader,
        UAPI_VAR_LOADER_INFO,
        &loader_info,
    ));
    vars.push(VolatileEfiVar::new_utf16(
        HandoffVendor::UapiLoader,
        UAPI_VAR_LOADER_TIME_INIT_USEC,
        &init_str,
    ));
    vars.push(VolatileEfiVar::new_utf16(
        HandoffVendor::UapiLoader,
        UAPI_VAR_LOADER_TIME_EXEC_USEC,
        &exec_str,
    ));
    if let Some(ref uuid) = loader_uuid {
        vars.push(VolatileEfiVar::new_utf16(
            HandoffVendor::UapiLoader,
            UAPI_VAR_LOADER_DEVICE_PART_UUID,
            uuid,
        ));
    }
    vars.push(VolatileEfiVar::new_u64_le(
        HandoffVendor::UapiLoader,
        UAPI_VAR_LOADER_FEATURES,
        payload.loader_features,
    ));

    // 2. DeckBoot independent volatile provenance variables
    vars.push(VolatileEfiVar::new_utf16(
        HandoffVendor::DeckBoot,
        DECKBOOT_VAR_VERSION,
        &payload.version,
    ));
    vars.push(VolatileEfiVar::new_utf16(
        HandoffVendor::DeckBoot,
        DECKBOOT_VAR_SOURCE,
        payload.source.as_str(),
    ));
    vars.push(VolatileEfiVar::new_utf16(
        HandoffVendor::DeckBoot,
        DECKBOOT_VAR_TARGET_ID,
        &payload.target_id,
    ));
    if let Some(ref uuid) = target_uuid {
        vars.push(VolatileEfiVar::new_utf16(
            HandoffVendor::DeckBoot,
            DECKBOOT_VAR_TARGET_PART_UUID,
            uuid,
        ));
    }
    if let Some(ref uuid) = loader_uuid {
        vars.push(VolatileEfiVar::new_utf16(
            HandoffVendor::DeckBoot,
            DECKBOOT_VAR_DEVICE_PART_UUID,
            uuid,
        ));
    }
    vars.push(VolatileEfiVar::new_utf16(
        HandoffVendor::DeckBoot,
        DECKBOOT_VAR_TIME_INIT_USEC,
        &init_str,
    ));
    vars.push(VolatileEfiVar::new_utf16(
        HandoffVendor::DeckBoot,
        DECKBOOT_VAR_TIME_EXEC_USEC,
        &exec_str,
    ));

    vars
}

/// Decodes a UTF-16LE NUL-terminated volatile handoff string variable.
#[must_use]
pub fn decode_handoff_string(bytes: &[u8]) -> Option<String> {
    decode_utf16le_nul(bytes)
}

/// Decodes a UTF-16LE NUL-terminated ASCII decimal microsecond timestamp variable.
#[must_use]
pub fn decode_handoff_u64_decimal(bytes: &[u8]) -> Option<u64> {
    let text = decode_utf16le_nul(bytes)?;
    text.trim().parse::<u64>().ok()
}

/// Decodes the 8-byte little-endian UAPI `LoaderFeatures` bitmask variable.
#[must_use]
pub fn decode_loader_features(bytes: &[u8]) -> Option<u64> {
    decode_u64_le(bytes).ok()
}

fn normalized_non_empty_uuid(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_ascii_lowercase())
    }
}
