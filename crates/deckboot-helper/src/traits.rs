use crate::model::{
    BootGuardReport, DeployedServiceInfo, EfiVarRecord, HelperError, HelperStatus,
    HostEspCandidate, InstallReport, InstallRequest, PreflightReport, RemovedServiceInfo,
    UninstallReport, UninstallRequest, WriteConfigReport,
};

/// Platform-agnostic UEFI NVRAM variable backend (`efivarfs` on SteamOS `#9`,
/// `Get/SetFirmwareEnvironmentVariableExW` on Windows `#10`, in-memory mock in tests).
pub trait FirmwareBackend {
    /// Reads a UEFI variable under `guid` (hyphenated lowercase, no braces) and `name`.
    fn read_var(&self, guid: &str, name: &str) -> Result<Option<EfiVarRecord>, HelperError>;

    /// Writes a UEFI variable atomically with the given UEFI attribute bitmask.
    fn write_var(
        &self,
        guid: &str,
        name: &str,
        attributes: u32,
        data: &[u8],
    ) -> Result<(), HelperError>;

    /// Deletes a UEFI variable (succeeds if already absent).
    fn delete_var(&self, guid: &str, name: &str) -> Result<(), HelperError>;

    /// Lists all existing `BootXXXX` option numbers under `EFI_GLOBAL_VARIABLE_GUID`.
    fn list_boot_vars(&self) -> Result<Vec<u16>, HelperError>;
}

/// Platform-agnostic Host ESP file backend strictly confined to `<host_esp>/EFI/deckboot/`.
///
/// Implementations MUST enforce zero-overwrite confinement: writes and deletes may NEVER
/// escape `<host_esp>/EFI/deckboot/` or modify native OS bootloaders.
pub trait EspBackend {
    /// Reads a file strictly inside `<esp>/EFI/deckboot/<rel_name>`.
    fn read_deckboot_file(
        &self,
        esp: &HostEspCandidate,
        rel_name: &str,
    ) -> Result<Option<Vec<u8>>, HelperError>;

    /// Atomically writes `<esp>/EFI/deckboot/<rel_name>` via write-temp -> SHA-256 read-back
    /// verification -> atomic rename + parent directory sync.
    fn atomic_write_deckboot_file(
        &self,
        esp: &HostEspCandidate,
        rel_name: &str,
        data: &[u8],
        expected_sha256: &str,
    ) -> Result<String, HelperError>;

    /// Removes ONLY `<esp>/EFI/deckboot/` and its contents. Returns `true` if it existed.
    fn remove_deckboot_dir(&self, esp: &HostEspCandidate) -> Result<bool, HelperError>;

    /// Read-only existence check for a relative path on the ESP (used for diagnostics in `#11`).
    fn file_exists_on_esp(
        &self,
        esp: &HostEspCandidate,
        rel_path: &str,
    ) -> Result<bool, HelperError>;
}

/// Platform-agnostic OS service & Boot Guard lifecycle backend (systemd on SteamOS `#9`,
/// Task Scheduler COM on Windows `#10`).
pub trait ServiceBackend {
    /// Deploys persistent helper directory/binary and OS service/guard units.
    fn deploy_helper_and_units(
        &self,
        enable_boot_guard: bool,
    ) -> Result<DeployedServiceInfo, HelperError>;

    /// Enables or disables the optional Boot Guard without altering other OS boot entries.
    fn set_boot_guard_enabled(&self, enabled: bool) -> Result<BootGuardReport, HelperError>;

    /// Reports whether the optional Boot Guard service/task is currently enabled.
    fn is_boot_guard_enabled(&self) -> Result<bool, HelperError>;

    /// Disables and removes service/guard units and persistent helper files (preserving
    /// snapshots when `keep_snapshots == true`).
    fn remove_service_and_helper(
        &self,
        keep_snapshots: bool,
    ) -> Result<RemovedServiceInfo, HelperError>;
}

/// Platform-agnostic host environment probe (block/mount discovery + reading staged `.efi`).
pub trait HostProbe {
    /// Enumerates mounted/discoverable ESP candidates for Host ESP validation.
    fn probe_esp_candidates(&self) -> Result<Vec<HostEspCandidate>, HelperError>;

    /// Reads a candidate `deckboot.efi` binary from `source_path` with size enforcement.
    fn read_source_efi(&self, source_path: &str) -> Result<Vec<u8>, HelperError>;
}

/// Composite platform trait powering [`crate::HelperCore`] across SteamOS (`#9`),
/// Windows (`#10`), and Boot Guard / Diagnostics / Snapshots (`#11`).
pub trait HelperPlatform {
    type Firmware: FirmwareBackend;
    type Esp: EspBackend;
    type Service: ServiceBackend;
    type Probe: HostProbe;

    fn firmware(&self) -> &Self::Firmware;
    fn esp(&self) -> &Self::Esp;
    fn service(&self) -> &Self::Service;
    fn probe(&self) -> &Self::Probe;
}

/// Object-safe whitelisted Privileged Helper dispatch surface implemented by [`crate::HelperCore`].
///
/// Strictly exposes only approved boot management operations — NEVER arbitrary file write
/// or arbitrary command execution (ADR-0003).
pub trait HelperDispatch: Send + Sync {
    fn preflight(&self) -> Result<PreflightReport, HelperError>;
    fn status(&self) -> Result<HelperStatus, HelperError>;
    fn install(&self, request: InstallRequest) -> Result<InstallReport, HelperError>;
    fn uninstall(&self, request: UninstallRequest) -> Result<UninstallReport, HelperError>;
    fn set_boot_guard(&self, enabled: bool) -> Result<BootGuardReport, HelperError>;
    fn write_config(&self, toml_content: &str) -> Result<WriteConfigReport, HelperError>;
}
