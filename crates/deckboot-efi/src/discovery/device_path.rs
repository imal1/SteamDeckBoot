//! Pure `no_std` binary UEFI DevicePath inspection, GUID formatting, and storage media classification.

use alloc::string::String;
use alloc::vec::Vec;

const DEVICE_TYPE_MESSAGING: u8 = 0x03;
const DEVICE_TYPE_MEDIA: u8 = 0x04;
const DEVICE_TYPE_END: u8 = 0x7F;

const SUBTYPE_MESSAGING_ATAPI: u8 = 1;
const SUBTYPE_MESSAGING_SCSI: u8 = 2;
const SUBTYPE_MESSAGING_USB: u8 = 5;
const SUBTYPE_MESSAGING_USB_CLASS: u8 = 15;
const SUBTYPE_MESSAGING_USB_WWID: u8 = 16;
const SUBTYPE_MESSAGING_SATA: u8 = 18;
const SUBTYPE_MESSAGING_NVME_NAMESPACE: u8 = 23;
const SUBTYPE_MESSAGING_SD: u8 = 26;
const SUBTYPE_MESSAGING_EMMC: u8 = 29;

const SUBTYPE_MEDIA_HARD_DRIVE: u8 = 1;
const SUBTYPE_END_ENTIRE: u8 = 0xFF;

const HARD_DRIVE_NODE_MIN_LEN: usize = 42;
const PARTITION_FORMAT_GPT: u8 = 0x02;
const SIGNATURE_TYPE_GUID: u8 = 0x02;

/// Physical storage medium class attached to each discovered Boot Target.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum MediaKind {
    Internal,
    SdCard,
    External,
    Unknown,
}

impl MediaKind {
    /// Stable lowercase tag for logs, diagnostics, and serialized identifiers.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::SdCard => "sd",
            Self::External => "external",
            Self::Unknown => "unknown",
        }
    }

    /// Human-readable display badge label.
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Internal => "Internal",
            Self::SdCard => "SD Card",
            Self::External => "External",
            Self::Unknown => "Unknown",
        }
    }
}

/// Bus hint decoded from UEFI `MESSAGING` device path nodes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DeviceBusHint {
    Nvme,
    Emmc,
    SataOrScsi,
    SdCard,
    Usb,
    #[default]
    Unknown,
}

/// Partition geometry & signature decoded from a UEFI `MEDIA_HARD_DRIVE` node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HardDriveNodeInfo {
    pub partition_number: u32,
    pub partition_start: u64,
    pub partition_size: u64,
    pub is_gpt: bool,
    /// UEFI/GPT mixed-endian 16-byte GUID when `is_gpt` and signature type is GUID.
    pub gpt_part_uuid: Option<[u8; 16]>,
}

/// Summary extracted from raw packed `EFI_DEVICE_PATH_PROTOCOL` bytes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DevicePathFacts {
    pub bus_hint: DeviceBusHint,
    pub hard_drive: Option<HardDriveNodeInfo>,
    /// Raw DevicePath node bytes preceding `MEDIA_HARD_DRIVE`, identifying the parent disk.
    pub disk_prefix: Vec<u8>,
}

/// Walks packed binary `EFI_DEVICE_PATH_PROTOCOL` nodes without panicking on corrupt input.
#[must_use]
pub fn inspect_device_path(bytes: &[u8]) -> DevicePathFacts {
    let mut facts = DevicePathFacts::default();
    let mut offset = 0usize;

    while offset + 4 <= bytes.len() {
        let dev_type = bytes[offset];
        let sub_type = bytes[offset + 1];
        let node_len = usize::from(u16::from_le_bytes([bytes[offset + 2], bytes[offset + 3]]));
        if node_len < 4 {
            break;
        }
        let Some(node_end) = offset.checked_add(node_len) else {
            break;
        };
        if node_end > bytes.len() {
            break;
        }

        if dev_type == DEVICE_TYPE_END && sub_type == SUBTYPE_END_ENTIRE {
            break;
        }

        if dev_type == DEVICE_TYPE_MESSAGING {
            let candidate = match sub_type {
                SUBTYPE_MESSAGING_USB
                | SUBTYPE_MESSAGING_USB_CLASS
                | SUBTYPE_MESSAGING_USB_WWID => DeviceBusHint::Usb,
                SUBTYPE_MESSAGING_SD => DeviceBusHint::SdCard,
                SUBTYPE_MESSAGING_NVME_NAMESPACE => DeviceBusHint::Nvme,
                SUBTYPE_MESSAGING_EMMC => DeviceBusHint::Emmc,
                SUBTYPE_MESSAGING_SATA | SUBTYPE_MESSAGING_SCSI | SUBTYPE_MESSAGING_ATAPI => {
                    DeviceBusHint::SataOrScsi
                }
                _ => DeviceBusHint::Unknown,
            };
            // USB and SD take precedence over parent PCI/SATA/SCSI controller nodes.
            if candidate != DeviceBusHint::Unknown
                && (facts.bus_hint == DeviceBusHint::Unknown
                    || matches!(candidate, DeviceBusHint::Usb | DeviceBusHint::SdCard))
            {
                facts.bus_hint = candidate;
            }
        } else if dev_type == DEVICE_TYPE_MEDIA
            && sub_type == SUBTYPE_MEDIA_HARD_DRIVE
            && node_len >= HARD_DRIVE_NODE_MIN_LEN
            && facts.hard_drive.is_none()
        {
            facts.disk_prefix = bytes[..offset].to_vec();
            let node = &bytes[offset..node_end];
            let partition_number = u32::from_le_bytes([node[4], node[5], node[6], node[7]]);
            let partition_start = u64::from_le_bytes([
                node[8], node[9], node[10], node[11], node[12], node[13], node[14], node[15],
            ]);
            let partition_size = u64::from_le_bytes([
                node[16], node[17], node[18], node[19], node[20], node[21], node[22], node[23],
            ]);
            let mut sig = [0u8; 16];
            sig.copy_from_slice(&node[24..40]);
            let format = node[40];
            let sig_type = node[41];
            let is_gpt = format == PARTITION_FORMAT_GPT;
            let gpt_part_uuid = if is_gpt && sig_type == SIGNATURE_TYPE_GUID && sig != [0u8; 16] {
                Some(sig)
            } else {
                None
            };
            facts.hard_drive = Some(HardDriveNodeInfo {
                partition_number,
                partition_start,
                partition_size,
                is_gpt,
                gpt_part_uuid,
            });
        }

        offset = node_end;
    }

    facts
}

/// Classifies a volume's storage `MediaKind` from its DevicePath bus hint and `BlockIO` removable flag.
#[must_use]
pub const fn classify_media_kind(bus_hint: DeviceBusHint, is_removable: Option<bool>) -> MediaKind {
    match bus_hint {
        DeviceBusHint::Usb => MediaKind::External,
        DeviceBusHint::SdCard => MediaKind::SdCard,
        DeviceBusHint::Nvme | DeviceBusHint::Emmc | DeviceBusHint::SataOrScsi => {
            if matches!(is_removable, Some(true)) {
                MediaKind::External
            } else {
                MediaKind::Internal
            }
        }
        DeviceBusHint::Unknown => match is_removable {
            Some(true) => MediaKind::External,
            Some(false) => MediaKind::Internal,
            None => MediaKind::Unknown,
        },
    }
}

/// Formats a 16-byte UEFI/GPT mixed-endian GUID into canonical lowercase hyphenated text
/// (`xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`), matching `uguid::Guid::to_string()`.
#[must_use]
pub fn format_uefi_guid(bytes: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let order: [usize; 16] = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    let mut out = String::with_capacity(36);
    for (pos, &idx) in order.iter().enumerate() {
        if matches!(pos, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        let b = bytes[idx];
        out.push(char::from(HEX[(b >> 4) as usize]));
        out.push(char::from(HEX[(b & 0x0f) as usize]));
    }
    out
}
