use std::fmt;

use serde::{Deserialize, Serialize};

/// Canonical Host ESP relative directory for DeckBoot assets & config (ADR-0008).
pub const DECKBOOT_ESP_REL_DIR: &str = "EFI/deckboot";

/// Canonical Host ESP relative filename for the Boot Manager UEFI binary (ADR-0008).
pub const DECKBOOT_EFI_FILENAME: &str = "deckboot.efi";

/// Canonical Host ESP relative filename for DeckBoot TOML configuration.
pub const DECKBOOT_CONFIG_FILENAME: &str = "deckboot.toml";

/// Canonical Host ESP relative filename for Boot-Loop Guard state (ADR-0007).
pub const DECKBOOT_STATE_FILENAME: &str = "state.bin";

/// Canonical UEFI backslash path for the Boot Manager binary on Host ESP.
pub const DECKBOOT_EFI_UEFI_PATH: &str = "\\EFI\\deckboot\\deckboot.efi";

/// Standard GPT EFI System Partition (ESP) Type GUID (UEFI Spec §5.3.3).
pub const GPT_ESP_TYPE_GUID: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";

/// Minimum required free bytes on Host ESP before installing DeckBoot (16 MiB).
pub const MIN_ESP_FREE_BYTES: u64 = 16 * 1024 * 1024;

/// Maximum permitted size for `deckboot.efi` (32 MiB).
pub const MAX_EFI_BYTES: usize = 32 * 1024 * 1024;

/// Maximum permitted size for `deckboot.toml` (same as UEFI).
pub const MAX_CONFIG_BYTES: usize = boot_config::MAX_CONFIG_BYTES;

/// Canonical SteamOS persistent helper directory (ADR-0008; survives A/B updates via `/opt`).
pub const STEAMOS_OPT_DIR: &str = "/opt/deckboot";

/// Canonical SteamOS persistent snapshots directory (under `/opt/deckboot` since `/var` is A/B split).
pub const STEAMOS_SNAPSHOT_DIR: &str = "/opt/deckboot/snapshots";

/// Canonical SteamOS systemd unit directory (preserved by `/usr/lib/rauc/atomic-update-keep.conf`).
pub const STEAMOS_SYSTEMD_DIR: &str = "/etc/systemd/system";

/// Canonical SteamOS Varlink socket path managed by `deckboot-helper.socket`.
pub const STEAMOS_HELPER_SOCKET: &str = "/run/deckboot/helper.sock";

/// Canonical systemd unit names managed by the SteamOS Privileged Helper.
pub const UNIT_HELPER_SOCKET: &str = "deckboot-helper.socket";
pub const UNIT_HELPER_SERVICE: &str = "deckboot-helper.service";
pub const UNIT_BOOT_GUARD_SERVICE: &str = "deckboot-guard.service";

/// Canonical Windows persistent helper directory under `%ProgramData%` (ADR-0008).
pub const WINDOWS_PROGRAM_DATA_SUBDIR: &str = "DeckBoot";

/// Canonical Windows default persistent helper directory when `%ProgramData%` is `C:\ProgramData`.
pub const WINDOWS_DEFAULT_PROGRAM_DATA: &str = "C:\\ProgramData";

/// Canonical Windows deployed helper executable filename.
pub const WINDOWS_HELPER_EXE_NAME: &str = "deckboot-helper.exe";

/// Canonical Windows Task Scheduler 2.0 folder path for DeckBoot tasks.
pub const WINDOWS_TASK_FOLDER: &str = "\\DeckBoot";

/// Canonical Windows Task Scheduler 2.0 Boot Guard task name.
pub const WINDOWS_TASK_NAME: &str = "BootGuard";

/// Canonical Windows Task Scheduler 2.0 full Boot Guard task path (`\DeckBoot\BootGuard`).
pub const WINDOWS_TASK_FULL_PATH: &str = "\\DeckBoot\\BootGuard";

/// Canonical Windows Task Scheduler principal SID/account for silent boot-time Boot Guard.
pub const WINDOWS_TASK_SYSTEM_ACCOUNT: &str = "NT AUTHORITY\\SYSTEM";

/// UEFI Secure Boot firmware state.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
#[cfg_attr(target_os = "linux", zlink(rename_all = "snake_case"))]
#[serde(rename_all = "snake_case")]
pub enum SecureBootState {
    Disabled,
    Enabled,
    Unknown,
}

/// Raw UEFI variable record returned by [`crate::FirmwareBackend`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EfiVarRecord {
    pub attributes: u32,
    pub data: Vec<u8>,
}

/// Candidate storage partition discovered by [`crate::HostProbe`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct HostEspCandidate {
    /// Mounted filesystem root (e.g. `/esp` on SteamOS, `\\?\Volume{...}\` on Windows).
    pub mount_path: String,
    /// Underlying block device path if known (e.g. `/dev/nvme0n1p1`).
    pub device_path: Option<String>,
    /// GPT partition label if present (e.g. `"esp"`, `"efi-A"`, `"efi-B"`).
    pub part_label: Option<String>,
    /// GPT partition type GUID (lowercase hyphenated; genuine ESP is [`GPT_ESP_TYPE_GUID`]).
    pub part_type_guid: Option<String>,
    /// GPT unique partition GUID (lowercase hyphenated).
    pub part_uuid: Option<String>,
    /// 1-based GPT partition number for UEFI `HD(...)` DevicePath construction.
    pub partition_number: u32,
    /// Partition start LBA for UEFI `HD(...)` DevicePath construction.
    pub partition_start_lba: u64,
    /// Partition size in LBAs for UEFI `HD(...)` DevicePath construction.
    pub partition_size_lba: u64,
    /// Available free space on this filesystem in bytes.
    pub free_bytes: u64,
    /// Total filesystem capacity in bytes.
    pub total_bytes: u64,
    /// Whether the mount is writable.
    pub writable: bool,
}

/// Validated Host ESP summary returned in reports.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct HostEspInfo {
    pub mount_path: String,
    pub device_path: Option<String>,
    pub part_label: Option<String>,
    pub part_uuid: String,
    pub free_bytes: u64,
    pub total_bytes: u64,
}

impl HostEspInfo {
    #[must_use]
    pub fn from_candidate(candidate: &HostEspCandidate) -> Self {
        Self {
            mount_path: candidate.mount_path.clone(),
            device_path: candidate.device_path.clone(),
            part_label: candidate.part_label.clone(),
            part_uuid: candidate.part_uuid.clone().unwrap_or_default(),
            free_bytes: candidate.free_bytes,
            total_bytes: candidate.total_bytes,
        }
    }
}

/// Decoded UEFI Firmware Boot Entry (`BootXXXX`) summary.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct FirmwareBootEntryInfo {
    pub boot_num: u16,
    pub active: bool,
    pub description: String,
    pub gpt_part_uuid: Option<String>,
    pub efi_file_path: Option<String>,
    pub is_deckboot: bool,
    pub is_ephemeral: bool,
    pub is_firmware_generic: bool,
    pub is_native_os: bool,
}

/// Summary of volatile Boot Handoff Metadata read from runtime EFI variables (ADR-0005).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct BootHandoffSummary {
    pub booted_via_deckboot: bool,
    pub deckboot_version: Option<String>,
    pub source: Option<String>,
    pub target_id: Option<String>,
    pub target_part_uuid: Option<String>,
    pub device_part_uuid: Option<String>,
    pub time_init_usec: Option<u64>,
    pub time_exec_usec: Option<u64>,
    pub uapi_loader_info: Option<String>,
    pub uapi_device_part_uuid: Option<String>,
}

/// Preflight check report (blocks installation whenever `ok == false`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct PreflightReport {
    pub ok: bool,
    pub secure_boot_state: SecureBootState,
    pub host_esp: Option<HostEspInfo>,
    pub native_boot_entries: Vec<FirmwareBootEntryInfo>,
    pub existing_deckboot_entry: Option<u16>,
    pub blockers: Vec<String>,
    pub warnings: Vec<String>,
}

/// Live Privileged Helper status report.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct HelperStatus {
    pub helper_version: String,
    pub secure_boot_state: SecureBootState,
    pub host_esp_path: Option<String>,
    pub host_esp_part_uuid: Option<String>,
    pub installed: bool,
    pub deckboot_efi_present: bool,
    pub deckboot_efi_sha256: Option<String>,
    pub deckboot_boot_num: Option<u16>,
    pub deckboot_is_first_in_boot_order: bool,
    pub boot_guard_enabled: bool,
    pub boot_order: Vec<u16>,
    pub boot_entries: Vec<FirmwareBootEntryInfo>,
    pub handoff: BootHandoffSummary,
}

/// Request payload for zero-overwrite installation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct InstallRequest {
    pub efi_source_path: String,
    pub enable_boot_guard: bool,
    pub initial_config_toml: Option<String>,
}

/// Result of a completed zero-overwrite installation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct InstallReport {
    pub host_esp_path: String,
    pub installed_efi_path: String,
    pub efi_sha256: String,
    pub deckboot_boot_num: u16,
    pub boot_order: Vec<u16>,
    pub boot_guard_enabled: bool,
    pub deployed_helper_dir: String,
    pub deployed_units: Vec<String>,
}

/// Request payload for safe uninstall.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct UninstallRequest {
    pub keep_snapshots: bool,
}

/// Result of a completed safe uninstall.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct UninstallReport {
    pub restored_boot_order: Vec<u16>,
    pub removed_deckboot_boot_num: Option<u16>,
    pub removed_ephemeral_boot_num: Option<u16>,
    pub removed_esp_dir: bool,
    pub removed_units: Vec<String>,
    pub removed_helper_dir: bool,
    /// At least one helper file or directory is scheduled for removal at reboot.
    #[serde(default)]
    pub cleanup_pending_reboot: bool,
    pub snapshots_preserved: bool,
}

/// Result of toggling the optional Boot Guard service.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct BootGuardReport {
    pub enabled: bool,
    #[serde(default)]
    pub config_synced: bool,
    pub warning: Option<String>,
    pub unit_name: String,
}

/// Result of atomically writing `<host_esp>/EFI/deckboot/deckboot.toml`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", derive(zlink::introspect::Type))]
pub struct WriteConfigReport {
    pub config_path: String,
    pub bytes_written: u64,
    pub sha256: String,
}

/// Service deployment metadata returned by [`crate::ServiceBackend::deploy_helper_and_units`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeployedServiceInfo {
    pub helper_dir: String,
    pub units: Vec<String>,
    pub boot_guard_enabled: bool,
}

/// Service removal metadata returned by [`crate::ServiceBackend::remove_service_and_helper`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemovedServiceInfo {
    pub removed_units: Vec<String>,
    pub removed_helper_dir: bool,
    pub cleanup_pending_reboot: bool,
    pub snapshots_preserved: bool,
}

/// Typed Privileged Helper errors shared across SteamOS (`#9`), Windows (`#10`), and Boot Guard (`#11`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum HelperError {
    SecureBootEnabled {
        detail: String,
    },
    SecureBootUnknown {
        detail: String,
    },
    HostEspInvalid {
        detail: String,
    },
    EspInsufficientSpace {
        available_bytes: u64,
        required_bytes: u64,
    },
    InvalidEfiImage {
        detail: String,
    },
    InvalidConfig {
        detail: String,
    },
    NoNativeBootEntry {
        detail: String,
    },
    PermissionDenied {
        detail: String,
    },
    NotInstalled {
        detail: String,
    },
    FirmwareIo {
        detail: String,
    },
    StorageIo {
        detail: String,
    },
    ServiceIo {
        detail: String,
    },
    IntegrityMismatch {
        detail: String,
    },
    ConfirmationRequired {
        detail: String,
    },
    SteamosLoaderInvalid {
        detail: String,
    },
    SnapshotNotFound {
        snapshot_id: String,
    },
    SnapshotCorrupted {
        snapshot_id: String,
        detail: String,
    },
}

impl fmt::Display for HelperError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SecureBootEnabled { detail } => write!(f, "Secure Boot is enabled: {detail}"),
            Self::SecureBootUnknown { detail } => {
                write!(f, "Secure Boot state could not be verified: {detail}")
            }
            Self::HostEspInvalid { detail } => write!(f, "valid Host ESP not found: {detail}"),
            Self::EspInsufficientSpace {
                available_bytes,
                required_bytes,
            } => write!(
                f,
                "insufficient Host ESP space: {available_bytes} bytes free, need at least {required_bytes} bytes"
            ),
            Self::InvalidEfiImage { detail } => write!(f, "invalid UEFI image: {detail}"),
            Self::InvalidConfig { detail } => write!(f, "invalid deckboot.toml config: {detail}"),
            Self::NoNativeBootEntry { detail } => {
                write!(f, "no valid native OS Firmware Boot Entry found: {detail}")
            }
            Self::PermissionDenied { detail } => write!(f, "permission denied: {detail}"),
            Self::NotInstalled { detail } => write!(f, "DeckBoot is not installed: {detail}"),
            Self::FirmwareIo { detail } => write!(f, "firmware NVRAM I/O error: {detail}"),
            Self::StorageIo { detail } => write!(f, "ESP storage I/O error: {detail}"),
            Self::ServiceIo { detail } => write!(f, "service management error: {detail}"),
            Self::IntegrityMismatch { detail } => {
                write!(f, "post-write integrity check failed: {detail}")
            }
            Self::ConfirmationRequired { detail } => {
                write!(f, "explicit user confirmation required: {detail}")
            }
            Self::SteamosLoaderInvalid { detail } => {
                write!(f, "SteamOS steamcl.efi loader invalid or missing: {detail}")
            }
            Self::SnapshotNotFound { snapshot_id } => {
                write!(f, "Boot Snapshot not found: {snapshot_id}")
            }
            Self::SnapshotCorrupted {
                snapshot_id,
                detail,
            } => write!(f, "Boot Snapshot '{snapshot_id}' is corrupted: {detail}"),
        }
    }
}

impl std::error::Error for HelperError {}
