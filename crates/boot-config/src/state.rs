//! Fixed-size 128-byte binary codec for `/esp/EFI/deckboot/state.bin` (`\EFI\deckboot\state.bin`),
//! powering Boot-Loop Guard (`#8`, ADR-0005, ADR-0007) and OS-side Boot Guard confirmation (`#11`).
//!
//! Layout (all multi-byte integers are Little-Endian; zero `unsafe` transmute, zero padding UB):
//!
//! | Offset   | Size | Field                     | Type       |
//! |----------|------|---------------------------|------------|
//! | `0..8`   | 8 B  | `magic`                   | `[u8; 8]`  |
//! | `8..10`  | 2 B  | `version`                 | `u16`      |
//! | `10..11` | 1 B  | `status`                  | `u8`       |
//! | `11..12` | 1 B  | `target_id_preview_len`   | `u8`       |
//! | `12..14` | 2 B  | `flags`                   | `u16`      |
//! | `14..16` | 2 B  | `reserved_header`         | `u16`      |
//! | `16..20` | 4 B  | `consecutive_unconfirmed` | `u32`      |
//! | `20..24` | 4 B  | `last_uefi_status`        | `u32`      |
//! | `24..32` | 8 B  | `target_id_hash`          | `u64`      |
//! | `32..40` | 8 B  | `boot_sequence`           | `u64`      |
//! | `40..104`| 64 B | `target_id_preview`       | `[u8; 64]` |
//! | `104..124`|20 B | `reserved`                | `[u8; 20]` |
//! | `124..128`| 4 B | `crc32` (IEEE over 0..124)| `u32`      |

use core::fmt;

/// Canonical UEFI backslash path for DeckBoot's Boot-Loop Guard state file on the Host ESP.
pub const UEFI_STATE_PATH: &str = "\\EFI\\deckboot\\state.bin";

/// Canonical Host ESP Linux path for DeckBoot's Boot-Loop Guard state file (ADR-0007).
pub const HOST_ESP_STATE_PATH: &str = "/esp/EFI/deckboot/state.bin";

/// Fixed on-disk size of `state.bin` (fits within a single 512-byte FAT sector).
pub const STATE_BIN_SIZE: usize = 128;

/// 8-byte ASCII magic header for `state.bin`.
pub const STATE_MAGIC: [u8; 8] = *b"DKBTSTAT";

/// Current binary format version of `state.bin`.
pub const STATE_VERSION: u16 = 1;

/// Maximum UTF-8 byte length stored in `target_id_preview`.
pub const TARGET_ID_PREVIEW_MAX_BYTES: usize = 64;

/// Flag bit indicating the recorded Boot Target is registered with OS-side Boot Guard (`#11`).
pub const FLAG_GUARDED_TARGET: u16 = 0x1;

/// Flag bit indicating the recorded launch was initiated by automatic countdown expiration.
pub const FLAG_AUTO_COUNTDOWN: u16 = 0x2;

/// Flag bit indicating the previous UEFI `LoadImage`/`StartImage` failed synchronously.
pub const FLAG_SYNC_START_FAILED: u16 = 0x4;

/// Flag bit indicating the launch used the BootNext Path rather than Chainload Path.
pub const FLAG_BOOTNEXT_PATH: u16 = 0x8;

const CRC_PAYLOAD_LEN: usize = 124;
const PREVIEW_OFFSET: usize = 40;
const CRC_OFFSET: usize = 124;

/// Lifecycle state persisted in `/esp/EFI/deckboot/state.bin`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum BootLoopStateStatus {
    /// Clean / no pending automatic boot confirmation.
    #[default]
    Idle = 0,
    /// UEFI armed this state right before an automatic countdown launch of a guarded target.
    PendingConfirm = 1,
    /// OS-side Boot Guard confirmed healthy boot completion (`#11`).
    Confirmed = 2,
    /// Boot-Loop Guard detected an unconfirmed guarded boot or synchronous launch failure and
    /// paused automatic countdown until cleared by a manual boot or OS confirmation.
    PausedAfterFailure = 3,
}

impl BootLoopStateStatus {
    #[must_use]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Idle),
            1 => Some(Self::PendingConfirm),
            2 => Some(Self::Confirmed),
            3 => Some(Self::PausedAfterFailure),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::PendingConfirm => "pending_confirm",
            Self::Confirmed => "confirmed",
            Self::PausedAfterFailure => "paused_after_failure",
        }
    }
}

/// Validation / corruption errors returned by [`BootLoopState::decode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateBinError {
    InvalidLength { found: usize, expected: usize },
    InvalidMagic,
    UnsupportedVersion { found: u16, supported: u16 },
    ChecksumMismatch { expected: u32, actual: u32 },
    InvalidStatus(u8),
    InvalidPreviewLength(u8),
    InvalidPreviewUtf8,
}

impl fmt::Display for StateBinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength { found, expected } => {
                write!(
                    f,
                    "invalid state.bin size ({found} bytes, expected {expected})"
                )
            }
            Self::InvalidMagic => write!(f, "invalid state.bin magic header"),
            Self::UnsupportedVersion { found, supported } => {
                write!(
                    f,
                    "unsupported state.bin version {found} (expected {supported})"
                )
            }
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "state.bin CRC-32 mismatch (expected 0x{expected:08X}, got 0x{actual:08X})"
            ),
            Self::InvalidStatus(raw) => write!(f, "invalid state.bin status discriminant {raw}"),
            Self::InvalidPreviewLength(len) => {
                write!(
                    f,
                    "invalid state.bin target_id_preview length {len} (max {TARGET_ID_PREVIEW_MAX_BYTES})"
                )
            }
            Self::InvalidPreviewUtf8 => write!(f, "state.bin target_id_preview is not valid UTF-8"),
        }
    }
}

/// Fixed-size 128-byte Boot-Loop Guard record stored on the Host ESP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootLoopState {
    pub status: BootLoopStateStatus,
    pub flags: u16,
    pub consecutive_unconfirmed: u32,
    pub last_uefi_status: u32,
    pub target_id_hash: u64,
    pub boot_sequence: u64,
    pub target_id_preview_len: u8,
    pub target_id_preview: [u8; TARGET_ID_PREVIEW_MAX_BYTES],
}

impl Default for BootLoopState {
    fn default() -> Self {
        Self::idle()
    }
}

impl BootLoopState {
    /// Returns a clean initial `Idle` state with zeroed counters and empty preview.
    #[must_use]
    pub const fn idle() -> Self {
        Self {
            status: BootLoopStateStatus::Idle,
            flags: 0,
            consecutive_unconfirmed: 0,
            last_uefi_status: 0,
            target_id_hash: 0,
            boot_sequence: 0,
            target_id_preview_len: 0,
            target_id_preview: [0u8; TARGET_ID_PREVIEW_MAX_BYTES],
        }
    }

    /// Returns the stored UTF-8 truncated canonical target identifier preview.
    #[must_use]
    pub fn target_id_preview(&self) -> &str {
        let len = usize::from(self.target_id_preview_len).min(TARGET_ID_PREVIEW_MAX_BYTES);
        core::str::from_utf8(&self.target_id_preview[..len]).unwrap_or("")
    }

    /// Returns `true` if `FLAG_GUARDED_TARGET` is set.
    #[must_use]
    pub const fn is_guarded_target(&self) -> bool {
        (self.flags & FLAG_GUARDED_TARGET) != 0
    }

    /// Returns `true` if `FLAG_AUTO_COUNTDOWN` is set.
    #[must_use]
    pub const fn is_auto_countdown(&self) -> bool {
        (self.flags & FLAG_AUTO_COUNTDOWN) != 0
    }

    /// Returns `true` when this state represents an unconfirmed automatic boot of a
    /// Boot-Guard-registered target (triggers Boot-Loop Guard pause on next UEFI startup).
    #[must_use]
    pub const fn is_pending_guarded_confirm(&self) -> bool {
        matches!(self.status, BootLoopStateStatus::PendingConfirm) && self.is_guarded_target()
    }

    /// Returns `true` when OS-side Boot Guard (`#11`) should confirm and clear this state.
    #[must_use]
    pub const fn needs_os_confirm(&self) -> bool {
        self.is_pending_guarded_confirm()
    }

    /// Returns `true` when `target_id` matches the recorded case-insensitive target hash.
    #[must_use]
    pub fn matches_target_id(&self, target_id: &str) -> bool {
        !target_id.is_empty() && self.target_id_hash == hash_target_id(target_id)
    }

    /// Arms a new `PendingConfirm` state immediately before an automatic countdown launch
    /// of a Boot-Guard-registered target (UEFI `#8`).
    #[must_use]
    pub fn arm_for_guarded_auto_boot(&self, target_id: &str, use_bootnext: bool) -> Self {
        let (preview, preview_len) = encode_utf8_preview(target_id);
        let mut flags = FLAG_GUARDED_TARGET | FLAG_AUTO_COUNTDOWN;
        if use_bootnext {
            flags |= FLAG_BOOTNEXT_PATH;
        }
        Self {
            status: BootLoopStateStatus::PendingConfirm,
            flags,
            consecutive_unconfirmed: self.consecutive_unconfirmed.saturating_add(1),
            last_uefi_status: 0,
            target_id_hash: hash_target_id(target_id),
            boot_sequence: self.boot_sequence.saturating_add(1),
            target_id_preview_len: preview_len,
            target_id_preview: preview,
        }
    }

    /// Marks the pending guarded boot as healthy and confirmed by OS-side Boot Guard (`#11`).
    #[must_use]
    pub fn confirm_os_boot(&self) -> Self {
        Self {
            status: BootLoopStateStatus::Confirmed,
            flags: self.flags & FLAG_GUARDED_TARGET,
            consecutive_unconfirmed: 0,
            last_uefi_status: 0,
            target_id_hash: self.target_id_hash,
            boot_sequence: self.boot_sequence.saturating_add(1),
            target_id_preview_len: self.target_id_preview_len,
            target_id_preview: self.target_id_preview,
        }
    }

    /// Disarms an unconfirmed `PendingConfirm` state into `PausedAfterFailure` when UEFI
    /// Boot-Loop Guard pauses automatic countdown on the subsequent boot (`#8`).
    #[must_use]
    pub fn disarm_after_pause(&self) -> Self {
        Self {
            status: BootLoopStateStatus::PausedAfterFailure,
            flags: self.flags & !FLAG_AUTO_COUNTDOWN,
            consecutive_unconfirmed: self.consecutive_unconfirmed,
            last_uefi_status: self.last_uefi_status,
            target_id_hash: self.target_id_hash,
            boot_sequence: self.boot_sequence.saturating_add(1),
            target_id_preview_len: self.target_id_preview_len,
            target_id_preview: self.target_id_preview,
        }
    }

    /// Records a synchronous UEFI `LoadImage`/`StartImage` failure for a guarded target.
    #[must_use]
    pub fn record_sync_boot_failure(&self, target_id: &str, uefi_status_low32: u32) -> Self {
        let (preview, preview_len) = encode_utf8_preview(target_id);
        Self {
            status: BootLoopStateStatus::PausedAfterFailure,
            flags: (self.flags & FLAG_GUARDED_TARGET) | FLAG_SYNC_START_FAILED,
            consecutive_unconfirmed: self.consecutive_unconfirmed,
            last_uefi_status: uefi_status_low32,
            target_id_hash: hash_target_id(target_id),
            boot_sequence: self.boot_sequence.saturating_add(1),
            target_id_preview_len: preview_len,
            target_id_preview: preview,
        }
    }

    /// Clears pending/paused failure state back to `Idle` when the user manually chooses a
    /// Boot Target in the interactive menu (`#8`).
    #[must_use]
    pub fn clear_for_manual_boot(
        &self,
        target_id: &str,
        guarded: bool,
        use_bootnext: bool,
    ) -> Self {
        let (preview, preview_len) = encode_utf8_preview(target_id);
        let mut flags = 0u16;
        if guarded {
            flags |= FLAG_GUARDED_TARGET;
        }
        if use_bootnext {
            flags |= FLAG_BOOTNEXT_PATH;
        }
        Self {
            status: BootLoopStateStatus::Idle,
            flags,
            consecutive_unconfirmed: 0,
            last_uefi_status: 0,
            target_id_hash: hash_target_id(target_id),
            boot_sequence: self.boot_sequence.saturating_add(1),
            target_id_preview_len: preview_len,
            target_id_preview: preview,
        }
    }

    /// Serializes this record into its exact fixed 128-byte Little-Endian wire format
    /// with IEEE 802.3 CRC-32 stored in bytes `124..128`.
    #[must_use]
    pub fn encode(&self) -> [u8; STATE_BIN_SIZE] {
        let mut out = [0u8; STATE_BIN_SIZE];
        out[0..8].copy_from_slice(&STATE_MAGIC);
        out[8..10].copy_from_slice(&STATE_VERSION.to_le_bytes());
        out[10] = self.status.as_u8();

        let safe_len = usize::from(self.target_id_preview_len).min(TARGET_ID_PREVIEW_MAX_BYTES);
        out[11] = safe_len as u8;
        out[12..14].copy_from_slice(&self.flags.to_le_bytes());
        // out[14..16] reserved_header = 0
        out[16..20].copy_from_slice(&self.consecutive_unconfirmed.to_le_bytes());
        out[20..24].copy_from_slice(&self.last_uefi_status.to_le_bytes());
        out[24..32].copy_from_slice(&self.target_id_hash.to_le_bytes());
        out[32..40].copy_from_slice(&self.boot_sequence.to_le_bytes());
        out[PREVIEW_OFFSET..PREVIEW_OFFSET + safe_len]
            .copy_from_slice(&self.target_id_preview[..safe_len]);
        // out[104..124] reserved = 0

        let crc = crc32_ieee(&out[..CRC_PAYLOAD_LEN]);
        out[CRC_OFFSET..STATE_BIN_SIZE].copy_from_slice(&crc.to_le_bytes());
        out
    }

    /// Decodes and strictly validates a 128-byte `state.bin` buffer.
    pub fn decode(bytes: &[u8]) -> Result<Self, StateBinError> {
        if bytes.len() != STATE_BIN_SIZE {
            return Err(StateBinError::InvalidLength {
                found: bytes.len(),
                expected: STATE_BIN_SIZE,
            });
        }
        if bytes[0..8] != STATE_MAGIC {
            return Err(StateBinError::InvalidMagic);
        }
        let version = u16::from_le_bytes([bytes[8], bytes[9]]);
        if version != STATE_VERSION {
            return Err(StateBinError::UnsupportedVersion {
                found: version,
                supported: STATE_VERSION,
            });
        }

        let stored_crc = u32::from_le_bytes([bytes[124], bytes[125], bytes[126], bytes[127]]);
        let computed_crc = crc32_ieee(&bytes[..CRC_PAYLOAD_LEN]);
        if stored_crc != computed_crc {
            return Err(StateBinError::ChecksumMismatch {
                expected: stored_crc,
                actual: computed_crc,
            });
        }

        let status = BootLoopStateStatus::from_u8(bytes[10])
            .ok_or(StateBinError::InvalidStatus(bytes[10]))?;

        let preview_len_u8 = bytes[11];
        let preview_len = usize::from(preview_len_u8);
        if preview_len > TARGET_ID_PREVIEW_MAX_BYTES {
            return Err(StateBinError::InvalidPreviewLength(preview_len_u8));
        }

        let mut target_id_preview = [0u8; TARGET_ID_PREVIEW_MAX_BYTES];
        target_id_preview[..preview_len]
            .copy_from_slice(&bytes[PREVIEW_OFFSET..PREVIEW_OFFSET + preview_len]);
        if core::str::from_utf8(&target_id_preview[..preview_len]).is_err() {
            return Err(StateBinError::InvalidPreviewUtf8);
        }

        let flags = u16::from_le_bytes([bytes[12], bytes[13]]);
        let consecutive_unconfirmed =
            u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let last_uefi_status = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        let target_id_hash = u64::from_le_bytes([
            bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
        ]);
        let boot_sequence = u64::from_le_bytes([
            bytes[32], bytes[33], bytes[34], bytes[35], bytes[36], bytes[37], bytes[38], bytes[39],
        ]);

        Ok(Self {
            status,
            flags,
            consecutive_unconfirmed,
            last_uefi_status,
            target_id_hash,
            boot_sequence,
            target_id_preview_len: preview_len_u8,
            target_id_preview,
        })
    }
}

/// Computes the standard IEEE 802.3 CRC-32 (`0xEDB88320` reflected polynomial, matches
/// UEFI `EFI_BOOT_SERVICES.CalculateCrc32` and `zlib.crc32` bit-for-bit).
#[must_use]
pub const fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    let mut i = 0;
    while i < data.len() {
        crc ^= data[i] as u32;
        let mut bit = 0;
        while bit < 8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
            bit += 1;
        }
        i += 1;
    }
    !crc
}

/// Computes a deterministic 64-bit FNV-1a hash over ASCII-uppercased canonical target ID bytes
/// so target matching is stable across UEFI and host OSes regardless of FAT casing.
#[must_use]
pub const fn hash_target_id(target_id: &str) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

    let bytes = target_id.as_bytes();
    let mut hash = FNV_OFFSET_BASIS;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i].to_ascii_uppercase();
        hash ^= b as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
        i += 1;
    }
    hash
}

fn encode_utf8_preview(target_id: &str) -> ([u8; TARGET_ID_PREVIEW_MAX_BYTES], u8) {
    let mut buf = [0u8; TARGET_ID_PREVIEW_MAX_BYTES];
    let mut len = 0usize;
    for ch in target_id.chars() {
        let char_len = ch.len_utf8();
        if len + char_len > TARGET_ID_PREVIEW_MAX_BYTES {
            break;
        }
        ch.encode_utf8(&mut buf[len..len + char_len]);
        len += char_len;
    }
    (buf, len as u8)
}
