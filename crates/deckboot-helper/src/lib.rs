pub mod audit;
pub mod auth;
pub mod boot_guard;
pub mod core;
pub mod device_path;
pub mod diagnostics;
pub mod fs_esp;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod model;
pub mod snapshots;
pub mod traits;
#[cfg(windows)]
pub mod windows;
pub mod windows_logic;

use boot_config::{VERSION, component_banner};

pub use crate::audit::{
    AUDIT_LOG_FILENAME, AuditLogReport, AuditOutcome, AuditRecord, INSTALL_STATE_FILENAME,
};
pub use crate::auth::{PeerAuthPolicy, PeerCredentials};
pub use crate::boot_guard::{BootGuardAction, BootGuardRunReport, RepairSteamOsReport};
pub use crate::core::{
    HelperCore, sha256_hex, validate_host_esp_candidate, validate_uefi_pe32_plus,
};
pub use crate::device_path::{build_gpt_hd_device_path, format_uefi_guid, parse_uefi_guid};
pub use crate::diagnostics::{
    DiagnosticCode, DiagnosticFinding, DiagnosticRisk, DiagnosticsReport,
    REPAIR_ACTION_STEAMOS_ENTRY, STEAMOS_LOADER_REL_PATH, STEAMOS_LOADER_UEFI_PATH,
};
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
pub use crate::snapshots::{
    RollbackSnapshotReport, SNAPSHOT_CONFIG_FILENAME, SNAPSHOT_MANIFEST_FILENAME,
    SNAPSHOT_PREV_EFI_FILENAME, SNAPSHOT_SCHEMA_VERSION, SnapshotBootEntry, SnapshotListReport,
    SnapshotManifest, SnapshotSummary,
};
pub use crate::traits::{
    EspBackend, FirmwareBackend, HelperDispatch, HelperPlatform, HostProbe, ServiceBackend,
};

/// Returns the canonical version banner for the Privileged Helper host binary.
#[must_use]
pub fn banner() -> String {
    component_banner("privileged-helper", VERSION)
}
