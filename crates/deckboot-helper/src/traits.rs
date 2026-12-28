use std::path::PathBuf;

use crate::audit::AuditLogReport;
use crate::boot_guard::{BootGuardRunReport, RepairSteamOsReport};
use crate::diagnostics::DiagnosticsReport;
use crate::model::{
    BootGuardReport, DeployedServiceInfo, EfiVarRecord, HelperError, HelperStatus,
    HostEspCandidate, InstallReport, InstallRequest, PreflightReport, RemovedServiceInfo,
    UninstallReport, UninstallRequest, WriteConfigReport,
};
use crate::snapshots::{RollbackSnapshotReport, SnapshotListReport, SnapshotSummary};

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

    /// Removes a single managed file when restoring its previous absence.
    fn remove_deckboot_file(
        &self,
        _esp: &HostEspCandidate,
        _name: &str,
    ) -> Result<(), HelperError> {
        Err(HelperError::StorageIo {
            detail: "backend does not support restoring an absent file".into(),
        })
    }

    /// Removes ONLY `<esp>/EFI/deckboot/` and its contents. Returns `true` if it existed.
    fn remove_deckboot_dir(&self, esp: &HostEspCandidate) -> Result<bool, HelperError>;

    /// Read-only existence check for a relative path on the ESP (used for diagnostics in `#11`).
    fn file_exists_on_esp(
        &self,
        esp: &HostEspCandidate,
        rel_path: &str,
    ) -> Result<bool, HelperError>;

    /// Header prefix and actual size for read-only native loader checks (including large UKIs).
    fn native_efi_header(
        &self,
        esp: &HostEspCandidate,
        path: &str,
    ) -> Result<Option<(Vec<u8>, u64)>, HelperError> {
        Ok(self.read_esp_file_readonly(esp, path)?.map(|bytes| {
            let size = bytes.len() as u64;
            (bytes, size)
        }))
    }

    /// Strictly read-only bounded file read on an ESP partition (e.g. verifying
    /// `\EFI\steamos\steamcl.efi` PE32+ integrity without ever writing outside `EFI/deckboot/`).
    fn read_esp_file_readonly(
        &self,
        _esp: &HostEspCandidate,
        _rel_path: &str,
    ) -> Result<Option<Vec<u8>>, HelperError> {
        Ok(None)
    }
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

    /// Persistent helper state directory for audit logs and expected-hash metadata
    /// (`/opt/deckboot/state` on SteamOS, `%ProgramData%\DeckBoot\state` on Windows).
    fn state_dir(&self) -> Option<PathBuf> {
        None
    }

    /// Secure the journal and check privileged storage before the first mutation.
    fn prepare_mutation_storage(
        &self,
        audit_dir: &std::path::Path,
        _action: &str,
    ) -> Result<(), HelperError> {
        crate::audit::ensure_private_dir(audit_dir)
    }

    /// Persistent audit directory. Production logs outlive removal of the installed helper.
    fn audit_dir(&self) -> Option<PathBuf> {
        self.state_dir()
    }

    /// Persistent Boot Snapshot storage directory
    /// (`/opt/deckboot/snapshots` on SteamOS, `%ProgramData%\DeckBoot\snapshots` on Windows).
    fn snapshots_dir(&self) -> Option<PathBuf> {
        None
    }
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
    /// Canonical stage-1 loader for this OS. Platforms without a guard cannot confirm a boot.
    const GUARD_LOADER_PATH: Option<&'static str> = None;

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
    fn read_audit_log(&self, limit: Option<u32>) -> Result<AuditLogReport, HelperError>;
    fn run_diagnostics(&self) -> Result<DiagnosticsReport, HelperError>;
    fn run_boot_guard(&self, force: bool) -> Result<BootGuardRunReport, HelperError>;
    fn repair_steamos_entry(&self, confirmed: bool) -> Result<RepairSteamOsReport, HelperError>;
    fn create_snapshot(&self, reason: Option<String>) -> Result<SnapshotSummary, HelperError>;
    fn list_snapshots(&self) -> Result<SnapshotListReport, HelperError>;
    fn rollback_snapshot(
        &self,
        snapshot_id: &str,
        confirmed: bool,
    ) -> Result<RollbackSnapshotReport, HelperError>;
}
