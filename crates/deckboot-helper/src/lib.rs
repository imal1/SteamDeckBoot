pub mod auth;
pub mod core;
pub mod device_path;
pub mod fs_esp;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod model;
pub mod traits;
#[cfg(windows)]
pub mod windows;
pub mod windows_logic;

use boot_config::{VERSION, component_banner};

pub use crate::auth::{PeerAuthPolicy, PeerCredentials};
pub use crate::core::{
    HelperCore, sha256_hex, validate_host_esp_candidate, validate_uefi_pe32_plus,
};
pub use crate::device_path::{build_gpt_hd_device_path, format_uefi_guid, parse_uefi_guid};
pub use crate::fs_esp::FsEspBackend;
pub use crate::model::{
    BootGuardReport, BootHandoffSummary, DECKBOOT_CONFIG_FILENAME, DECKBOOT_EFI_FILENAME,
    DECKBOOT_EFI_UEFI_PATH, DECKBOOT_ESP_REL_DIR, DECKBOOT_STATE_FILENAME, DeployedServiceInfo,
    EfiVarRecord, FirmwareBootEntryInfo, GPT_ESP_TYPE_GUID, HelperError, HelperStatus,
    HostEspCandidate, HostEspInfo, InstallReport, InstallRequest, MAX_CONFIG_BYTES, MAX_EFI_BYTES,
    MIN_ESP_FREE_BYTES, PreflightReport, RemovedServiceInfo, STEAMOS_HELPER_SOCKET,
    STEAMOS_OPT_DIR, STEAMOS_SNAPSHOT_DIR, STEAMOS_SYSTEMD_DIR, SecureBootState,
    UNIT_BOOT_GUARD_SERVICE, UNIT_HELPER_SERVICE, UNIT_HELPER_SOCKET, UninstallReport,
    UninstallRequest, WINDOWS_DEFAULT_PROGRAM_DATA, WINDOWS_HELPER_EXE_NAME,
    WINDOWS_PROGRAM_DATA_SUBDIR, WINDOWS_TASK_FOLDER, WINDOWS_TASK_FULL_PATH, WINDOWS_TASK_NAME,
    WINDOWS_TASK_SYSTEM_ACCOUNT, WriteConfigReport,
};
pub use crate::traits::{
    EspBackend, FirmwareBackend, HelperDispatch, HelperPlatform, HostProbe, ServiceBackend,
};

/// Returns the canonical version banner for the Privileged Helper host binary.
#[must_use]
pub fn banner() -> String {
    component_banner("privileged-helper", VERSION)
}
