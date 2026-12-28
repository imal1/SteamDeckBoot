//! Pure cross-platform Windows protocol, validation, planning, and state-machine logic.
//!
//! Compiled and unit-tested on ALL platforms (including Linux CI and Windows targets) and
//! reused directly by the `#[cfg(windows)]` native `windows-rs` adapters in [`crate::windows`].

use crate::device_path::{format_uefi_guid, parse_uefi_guid};
use crate::model::{
    GPT_ESP_TYPE_GUID, HelperError, HostEspCandidate, SecureBootState, WINDOWS_HELPER_EXE_NAME,
    WINDOWS_PROGRAM_DATA_SUBDIR, WINDOWS_TASK_FOLDER, WINDOWS_TASK_FULL_PATH, WINDOWS_TASK_NAME,
    WINDOWS_TASK_SYSTEM_ACCOUNT,
};

/// Win32 `ERROR_INVALID_FUNCTION` (returned by firmware APIs on legacy BIOS / non-UEFI hosts).
pub const WIN32_ERROR_INVALID_FUNCTION: u32 = 1;

/// Win32 `ERROR_ACCESS_DENIED`.
pub const WIN32_ERROR_ACCESS_DENIED: u32 = 5;

/// Win32 `ERROR_INSUFFICIENT_BUFFER` (returned when EFI variable payload exceeds buffer length).
pub const WIN32_ERROR_INSUFFICIENT_BUFFER: u32 = 122;

/// Win32 `ERROR_ENVVAR_NOT_FOUND` (returned when requested EFI variable does not exist).
pub const WIN32_ERROR_ENVVAR_NOT_FOUND: u32 = 203;

/// Win32 `ERROR_CANCELLED` (returned by `ShellExecuteExW("runas")` if user declines UAC prompt).
pub const WIN32_ERROR_CANCELLED: u32 = 1223;

/// Win32 `ERROR_NOT_ALL_ASSIGNED` (returned via `GetLastError()` after `AdjustTokenPrivileges`
/// succeeds syntactically yet failed to assign `SeSystemEnvironmentPrivilege`).
pub const WIN32_ERROR_NOT_ALL_ASSIGNED: u32 = 1300;

/// Win32 `ERROR_PRIVILEGE_NOT_HELD` (missing `SeSystemEnvironmentPrivilege`).
pub const WIN32_ERROR_PRIVILEGE_NOT_HELD: u32 = 1314;

/// Initial buffer size (bytes) used when reading a UEFI firmware variable on Windows.
pub const INITIAL_FIRMWARE_VAR_BUF_BYTES: usize = 512;

/// Hard upper bound (1 MiB) for buffer growth during `GetFirmwareEnvironmentVariableExW` retries.
pub const MAX_FIRMWARE_VAR_BUF_BYTES: usize = 1024 * 1024;

/// Formats a UEFI GUID string into the canonical braced lowercase form required by Windows
/// `GetFirmwareEnvironmentVariableExW` / `SetFirmwareEnvironmentVariableExW`
/// (e.g. `"{8be4df61-93ca-11d2-aa0d-00e098032b8c}"`).
pub fn format_win32_efi_guid(guid: &str) -> Result<String, HelperError> {
    if guid.contains('\0') {
        return Err(HelperError::FirmwareIo {
            detail: "UEFI variable GUID must not contain NUL bytes".to_string(),
        });
    }
    let bytes = parse_uefi_guid(guid).map_err(|_| HelperError::FirmwareIo {
        detail: format!("invalid UEFI variable GUID: '{guid}'"),
    })?;
    Ok(format!("{{{}}}", format_uefi_guid(&bytes)))
}

/// Encodes a Rust string into a NUL-terminated UTF-16LE buffer for Win32 `*W` APIs,
/// rejecting strings with interior NUL characters.
pub fn to_wide_nul(s: &str) -> Result<Vec<u16>, HelperError> {
    if s.contains('\0') {
        return Err(HelperError::FirmwareIo {
            detail: "Win32 wide string must not contain interior NUL bytes".to_string(),
        });
    }
    let mut out: Vec<u16> = s.encode_utf16().collect();
    out.push(0);
    Ok(out)
}

/// Verifies `GetLastError()` immediately after `AdjustTokenPrivileges`.
///
/// Per Microsoft docs, `AdjustTokenPrivileges` returns success even when the requested
/// privilege could not be assigned; `GetLastError() == ERROR_NOT_ALL_ASSIGNED` signals failure.
pub fn classify_privilege_adjust_error(last_error: u32) -> Result<(), HelperError> {
    match last_error {
        0 => Ok(()),
        WIN32_ERROR_NOT_ALL_ASSIGNED => Err(HelperError::PermissionDenied {
            detail: "AdjustTokenPrivileges failed with ERROR_NOT_ALL_ASSIGNED (1300): SeSystemEnvironmentPrivilege requires an elevated Administrator token".to_string(),
        }),
        WIN32_ERROR_PRIVILEGE_NOT_HELD | WIN32_ERROR_ACCESS_DENIED => {
            Err(HelperError::PermissionDenied {
                detail: format!(
                    "failed to enable SeSystemEnvironmentPrivilege (Win32 error {last_error})"
                ),
            })
        }
        other => Err(HelperError::FirmwareIo {
            detail: format!(
                "unexpected Win32 error {other} while enabling SeSystemEnvironmentPrivilege"
            ),
        }),
    }
}

/// Action to take after `GetFirmwareEnvironmentVariableExW` returns `0`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FirmwareReadAction {
    /// Retry the call with a larger buffer of the given byte length.
    RetryWithSize(usize),
    /// The variable does not exist (`ERROR_ENVVAR_NOT_FOUND`).
    NotFound,
    /// Caller lacks `SeSystemEnvironmentPrivilege` or elevation.
    PermissionDenied(String),
    /// Host firmware does not expose UEFI runtime variables (legacy BIOS).
    UnsupportedFirmware(String),
    /// Any other Win32 firmware I/O error.
    IoError(String),
}

/// Classifies `GetLastError()` after `GetFirmwareEnvironmentVariableExW` returns `0`.
#[must_use]
pub fn classify_firmware_read_error(
    last_error: u32,
    current_buf_len: usize,
    max_buf_len: usize,
) -> FirmwareReadAction {
    match last_error {
        WIN32_ERROR_ENVVAR_NOT_FOUND => FirmwareReadAction::NotFound,
        WIN32_ERROR_INSUFFICIENT_BUFFER => {
            if current_buf_len >= max_buf_len {
                return FirmwareReadAction::IoError(format!(
                    "UEFI variable exceeds maximum buffer cap ({max_buf_len} bytes)"
                ));
            }
            let grown = current_buf_len
                .max(INITIAL_FIRMWARE_VAR_BUF_BYTES)
                .saturating_mul(2)
                .min(max_buf_len);
            if grown <= current_buf_len {
                FirmwareReadAction::IoError(format!(
                    "UEFI variable buffer could not grow beyond {current_buf_len} bytes"
                ))
            } else {
                FirmwareReadAction::RetryWithSize(grown)
            }
        }
        WIN32_ERROR_PRIVILEGE_NOT_HELD | WIN32_ERROR_ACCESS_DENIED => {
            FirmwareReadAction::PermissionDenied(format!(
                "missing SeSystemEnvironmentPrivilege or Administrator access (Win32 error {last_error})"
            ))
        }
        WIN32_ERROR_INVALID_FUNCTION => FirmwareReadAction::UnsupportedFirmware(
            "UEFI firmware variables unavailable (Win32 ERROR_INVALID_FUNCTION; host may be running in legacy BIOS mode)".to_string(),
        ),
        other => FirmwareReadAction::IoError(format!(
            "GetFirmwareEnvironmentVariableExW failed with Win32 error {other}"
        )),
    }
}

/// Classifies `GetLastError()` after `SetFirmwareEnvironmentVariableExW` fails.
#[must_use]
pub fn classify_firmware_write_error(last_error: u32, var_name: &str) -> HelperError {
    match last_error {
        WIN32_ERROR_PRIVILEGE_NOT_HELD | WIN32_ERROR_ACCESS_DENIED => {
            HelperError::PermissionDenied {
                detail: format!(
                    "SetFirmwareEnvironmentVariableExW('{var_name}') denied (Win32 error {last_error}); requires elevated Administrator with SeSystemEnvironmentPrivilege"
                ),
            }
        }
        WIN32_ERROR_INVALID_FUNCTION => HelperError::FirmwareIo {
            detail: format!(
                "SetFirmwareEnvironmentVariableExW('{var_name}') unsupported (Win32 ERROR_INVALID_FUNCTION; host may be in legacy BIOS mode)"
            ),
        },
        other => HelperError::FirmwareIo {
            detail: format!(
                "SetFirmwareEnvironmentVariableExW('{var_name}') failed with Win32 error {other}"
            ),
        },
    }
}

/// Builds the deterministic sorted, deduplicated list of `BootXXXX` slot numbers to probe
/// via `GetFirmwareEnvironmentVariableExW` when enumerating firmware boot entries on Windows.
///
/// Covers:
/// - Every slot referenced in `BootOrder`, `BootCurrent`, and `BootNext`
/// - Standard OS and DeckBoot Ephemeral Boot Slot ranges (`0x0000..=0x01FF`)
/// - Insyde firmware generic range (`0x2000..=0x201F`, e.g., `Boot2001..Boot2003`)
#[must_use]
pub fn build_boot_var_probe_plan(
    boot_order: &[u16],
    boot_current: Option<u16>,
    boot_next: Option<u16>,
) -> Vec<u16> {
    let mut slots = Vec::with_capacity(boot_order.len() + 512 + 32 + 2);
    slots.extend_from_slice(boot_order);
    if let Some(cur) = boot_current {
        slots.push(cur);
    }
    if let Some(next) = boot_next {
        slots.push(next);
    }
    slots.extend(0x0000u16..=0x01FFu16);
    slots.extend(0x2000u16..=0x201Fu16);
    slots.sort_unstable();
    slots.dedup();
    slots
}

/// Parses raw UEFI `SecureBoot` and `SetupMode` 1-byte variable payloads.
#[must_use]
pub fn parse_secure_boot_and_setup_mode(
    secure_boot: Option<&[u8]>,
    setup_mode: Option<&[u8]>,
) -> (SecureBootState, Option<bool>) {
    let sb = match secure_boot {
        Some([0, ..]) => SecureBootState::Disabled,
        Some([1, ..]) => SecureBootState::Enabled,
        _ => SecureBootState::Unknown,
    };
    let setup = match setup_mode {
        Some([0, ..]) => Some(false),
        Some([1, ..]) => Some(true),
        _ => None,
    };
    (sb, setup)
}

/// Win32 `DRIVE_UNKNOWN` value returned by `GetDriveTypeW`.
pub const WIN32_DRIVE_UNKNOWN: u32 = 0;

/// Win32 `DRIVE_REMOVABLE` value returned by `GetDriveTypeW`.
pub const WIN32_DRIVE_REMOVABLE: u32 = 2;

/// Win32 `DRIVE_FIXED` value returned by `GetDriveTypeW`.
pub const WIN32_DRIVE_FIXED: u32 = 3;

/// Default sector size (bytes) when `IOCTL_DISK_GET_DRIVE_GEOMETRY_EX` does not report one.
pub const DEFAULT_SECTOR_BYTES: u32 = 512;

/// Raw volume & GPT partition metadata collected by Windows volume enumeration +
/// `IOCTL_DISK_GET_PARTITION_INFO_EX` + `GetDiskFreeSpaceExW` + `GetVolumeInformationW`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RawWindowsVolumeInfo {
    /// Volume GUID path from `FindFirstVolumeW` / `FindNextVolumeW` (e.g. `\\?\Volume{GUID}\`).
    pub volume_guid_path: String,
    /// `true` iff `PARTITION_INFORMATION_EX.PartitionStyle == PARTITION_STYLE_GPT`.
    pub is_gpt: bool,
    /// `PARTITION_INFORMATION_GPT.PartitionType` formatted as lowercase hyphenated GUID.
    pub partition_type_guid: Option<String>,
    /// `PARTITION_INFORMATION_GPT.PartitionId` formatted as lowercase hyphenated GUID.
    pub partition_guid: Option<String>,
    /// `PARTITION_INFORMATION_GPT.Name` (UTF-16 decoded, trimmed of trailing NULs).
    pub partition_name: Option<String>,
    /// 1-based GPT `PartitionNumber`.
    pub partition_number: u32,
    /// Partition start byte offset (`StartingOffset`).
    pub starting_offset_bytes: u64,
    /// Partition length in bytes (`PartitionLength`).
    pub partition_length_bytes: u64,
    /// Logical sector size in bytes (`BytesPerSector`, or `0` to default to 512).
    pub bytes_per_sector: u32,
    /// Available free space on the volume in bytes.
    pub free_bytes: u64,
    /// Total capacity on the volume in bytes.
    pub total_bytes: u64,
    /// `true` if `FILE_READ_ONLY_VOLUME` is set.
    pub read_only: bool,
    /// Optional `GetDriveTypeW` result (`DRIVE_FIXED = 3`, `DRIVE_REMOVABLE = 2`, etc.).
    pub drive_type: Option<u32>,
}

/// Validates and normalizes a Windows Volume GUID path to canonical `\\?\Volume{<lowercase-uuid>}\`.
pub fn normalize_volume_guid_path(raw: &str) -> Result<String, HelperError> {
    let trimmed = raw.trim();
    if trimmed.contains('\0') || trimmed.contains('/') || trimmed.contains("..") {
        return Err(HelperError::HostEspInvalid {
            detail: format!("invalid Windows Volume GUID path: '{raw}'"),
        });
    }
    let rest = trimmed
        .strip_prefix(r"\\?\Volume{")
        .or_else(|| trimmed.strip_prefix(r"\\?\volume{"))
        .ok_or_else(|| HelperError::HostEspInvalid {
            detail: format!("Windows Volume path must begin with '\\\\?\\Volume{{': '{raw}'"),
        })?;
    let without_trailing_slash = rest.strip_suffix('\\').unwrap_or(rest);
    let guid_str =
        without_trailing_slash
            .strip_suffix('}')
            .ok_or_else(|| HelperError::HostEspInvalid {
                detail: format!("Windows Volume path missing closing '}}': '{raw}'"),
            })?;
    if guid_str.contains('\\') || guid_str.contains('{') || guid_str.contains('}') {
        return Err(HelperError::HostEspInvalid {
            detail: format!("unexpected path components in Windows Volume path: '{raw}'"),
        });
    }
    let parsed = parse_uefi_guid(guid_str)?;
    Ok(format!(r"\\?\Volume{{{}}}\", format_uefi_guid(&parsed)))
}

/// Returns the device open path `\\?\Volume{<lowercase-uuid>}` (WITHOUT trailing `\`)
/// required by Win32 `CreateFileW` before issuing `IOCTL_DISK_GET_PARTITION_INFO_EX`.
pub fn volume_device_open_path(volume_guid_path: &str) -> Result<String, HelperError> {
    let normalized = normalize_volume_guid_path(volume_guid_path)?;
    Ok(normalized.trim_end_matches('\\').to_string())
}

/// Converts a byte offset or length into an LBA count using `bytes_per_sector`
/// (defaulting `0` to [`DEFAULT_SECTOR_BYTES`] = 512).
pub fn bytes_to_lba(bytes: u64, bytes_per_sector: u32) -> Result<u64, HelperError> {
    let sector = if bytes_per_sector == 0 {
        u64::from(DEFAULT_SECTOR_BYTES)
    } else {
        u64::from(bytes_per_sector)
    };
    if !bytes.is_multiple_of(sector) {
        return Err(HelperError::HostEspInvalid {
            detail: format!("byte offset/length {bytes} is not aligned to sector size {sector}"),
        });
    }
    Ok(bytes / sector)
}

/// Validates and converts a single [`RawWindowsVolumeInfo`] into a [`HostEspCandidate`].
///
/// Strictly enforces:
/// - GPT partition table (`is_gpt == true`)
/// - Standard GPT EFI System Partition type GUID (`PARTITION_SYSTEM_GUID = c12a7328-...`)
/// - Non-zero GPT `PartitionId` and `partition_number >= 1`
/// - Rejects SteamOS A/B Slot EFI partitions (`efi-A` / `efi-B`) even when dual-booting Windows
/// - Requires a confirmed fixed drive and measured sector size
pub fn convert_windows_volume(vol: &RawWindowsVolumeInfo) -> Result<HostEspCandidate, String> {
    convert_volume(vol, false)
}

fn convert_volume(
    vol: &RawWindowsVolumeInfo,
    include_ab_for_diagnostics: bool,
) -> Result<HostEspCandidate, String> {
    if !vol.is_gpt {
        return Err("volume is not on a GPT partition".to_string());
    }
    if vol.drive_type != Some(WIN32_DRIVE_FIXED) {
        return Err(format!(
            "volume drive type {:?} is not DRIVE_FIXED ({WIN32_DRIVE_FIXED})",
            vol.drive_type
        ));
    }
    if vol.bytes_per_sector < 512
        || !vol.bytes_per_sector.is_power_of_two()
        || vol.starting_offset_bytes == 0
        || vol.partition_length_bytes == 0
    {
        return Err("missing or invalid GPT sector geometry".to_string());
    }

    let mount_path =
        normalize_volume_guid_path(&vol.volume_guid_path).map_err(|e| e.to_string())?;
    let device_path = volume_device_open_path(&mount_path).map_err(|e| e.to_string())?;

    let ab_slot = vol
        .partition_name
        .as_deref()
        .is_some_and(crate::core::is_steamos_ab_slot_label);
    if ab_slot && !include_ab_for_diagnostics {
        return Err(format!(
            "partition {:?} is a forbidden SteamOS A/B Slot EFI",
            vol.partition_name
        ));
    }

    let normalized_type = vol
        .partition_type_guid
        .as_deref()
        .and_then(|g| parse_uefi_guid(g).ok())
        .map(|b| format_uefi_guid(&b));
    if !ab_slot && normalized_type.as_deref() != Some(GPT_ESP_TYPE_GUID) {
        return Err(format!(
            "partition type {:?} does not match PARTITION_SYSTEM_GUID ({GPT_ESP_TYPE_GUID})",
            vol.partition_type_guid
        ));
    }

    let Some(ref raw_part_guid) = vol.partition_guid else {
        return Err("missing GPT PartitionId GUID".to_string());
    };
    let part_guid_bytes = parse_uefi_guid(raw_part_guid).map_err(|e| e.to_string())?;
    if part_guid_bytes == [0u8; 16] {
        return Err("GPT PartitionId GUID is all zeroes".to_string());
    }
    let part_uuid = format_uefi_guid(&part_guid_bytes);

    if vol.partition_number == 0 {
        return Err("GPT PartitionNumber must be >= 1".to_string());
    }

    let start_lba =
        bytes_to_lba(vol.starting_offset_bytes, vol.bytes_per_sector).map_err(|e| e.to_string())?;
    let size_lba = bytes_to_lba(vol.partition_length_bytes, vol.bytes_per_sector)
        .map_err(|e| e.to_string())?;

    let part_label = vol
        .partition_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    Ok(HostEspCandidate {
        mount_path,
        device_path: Some(device_path),
        part_label,
        part_type_guid: normalized_type,
        part_uuid: Some(part_uuid),
        partition_number: vol.partition_number,
        partition_start_lba: start_lba,
        partition_size_lba: size_lba,
        free_bytes: vol.free_bytes,
        total_bytes: vol.total_bytes,
        writable: !ab_slot && !vol.read_only,
    })
}

/// Retain A/B partitions for diagnostics. These remain read-only and cannot pass Host ESP validation.
#[must_use]
pub fn windows_probe_candidates(volumes: &[RawWindowsVolumeInfo]) -> Vec<HostEspCandidate> {
    // Count known GPT ESPs *before* discarding incomplete volume records.
    // Native enumeration has already restricted this list to the system disk.
    let ambiguous = volumes
        .iter()
        .filter(|vol| {
            vol.is_gpt
                && matches!(
                    vol.drive_type,
                    None | Some(WIN32_DRIVE_UNKNOWN) | Some(WIN32_DRIVE_FIXED)
                )
                && vol
                    .partition_type_guid
                    .as_deref()
                    .and_then(|g| parse_uefi_guid(g).ok())
                    .is_some_and(|g| format_uefi_guid(&g) == GPT_ESP_TYPE_GUID)
                && !vol
                    .partition_name
                    .as_deref()
                    .is_some_and(crate::core::is_steamos_ab_slot_label)
        })
        .count()
        > 1;
    volumes
        .iter()
        .filter_map(|v| convert_volume(v, true).ok())
        .map(|mut candidate| {
            candidate.writable &= !ambiguous;
            candidate
        })
        .collect()
}

/// Filters raw Windows volumes down to valid internal GPT Host ESP candidates.
#[must_use]
pub fn select_windows_esp_candidates(volumes: &[RawWindowsVolumeInfo]) -> Vec<HostEspCandidate> {
    volumes
        .iter()
        .filter_map(|v| convert_windows_volume(v).ok())
        .collect()
}

/// Confined Windows persistent helper and snapshot paths under `%ProgramData%\DeckBoot`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WindowsInstallPaths {
    pub base_dir: String,
    pub helper_exe: String,
    pub state_dir: String,
    pub snapshots_dir: String,
}

/// Resolves and validates `%ProgramData%\DeckBoot` install & snapshot paths.
///
/// Enforces strict Windows drive-letter rooting (`X:\...`) and rejects UNC paths,
/// relative paths, NUL bytes, and `..` traversal segments.
pub fn resolve_program_data_paths(
    program_data_root: &str,
) -> Result<WindowsInstallPaths, HelperError> {
    let trimmed = program_data_root.trim();
    if trimmed.is_empty()
        || trimmed != program_data_root
        || trimmed.contains(['%', '"', '\r', '\n'])
        || trimmed.contains('\0')
        || trimmed.contains('/')
        || trimmed.starts_with(r"\\")
    {
        return Err(HelperError::ServiceIo {
            detail: format!("invalid Windows ProgramData root: '{program_data_root}'"),
        });
    }

    let bytes = trimmed.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return Err(HelperError::ServiceIo {
            detail: format!(
                "Windows ProgramData root must be an absolute drive path (e.g. C:\\ProgramData): '{program_data_root}'"
            ),
        });
    }

    let clean_root = trimmed.trim_end_matches('\\');
    for seg in clean_root.get(3..).unwrap_or_default().split('\\') {
        if seg.is_empty() || seg.ends_with(['.', ' ']) || seg.contains(':') {
            return Err(HelperError::ServiceIo {
                detail: format!(
                    "path traversal segment not permitted in ProgramData root: '{program_data_root}'"
                ),
            });
        }
    }

    let base_dir = format!("{clean_root}\\{WINDOWS_PROGRAM_DATA_SUBDIR}");
    let helper_exe = format!("{base_dir}\\{WINDOWS_HELPER_EXE_NAME}");
    let state_dir = format!("{base_dir}\\state");
    let snapshots_dir = format!("{base_dir}\\snapshots");

    Ok(WindowsInstallPaths {
        base_dir,
        helper_exe,
        state_dir,
        snapshots_dir,
    })
}

/// Windows Task Scheduler 2.0 trigger kinds used by DeckBoot's Boot Guard task.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BootGuardTaskTrigger {
    /// `TASK_TRIGGER_BOOT` — fires silently at Windows boot before user login.
    Boot,
    /// Optional `TASK_TRIGGER_LOGON` fallback trigger.
    LogonFallback,
}

/// Complete declarative specification for Windows Task Scheduler 2.0 `\DeckBoot\BootGuard`.
///
/// Consumed directly by `WindowsTaskSchedulerBackend` (`ITaskDefinition`) and validated by
/// [`validate_boot_guard_task_spec`] to enforce handheld battery-safe & least-surface invariants.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BootGuardTaskSpec {
    pub folder_path: String,
    pub task_name: String,
    pub full_path: String,
    pub author: String,
    pub description: String,
    pub principal_user_id: String,
    pub run_level_highest: bool,
    pub logon_service_account: bool,
    pub enabled: bool,
    pub disallow_start_if_on_batteries: bool,
    pub stop_if_going_on_batteries: bool,
    pub start_when_available: bool,
    pub allow_hard_terminate: bool,
    pub multiple_instances_ignore_new: bool,
    pub triggers: Vec<BootGuardTaskTrigger>,
    pub exec_path: String,
    pub exec_arguments: String,
}

/// Builds the canonical battery-safe `SYSTEM` Task Scheduler 2.0 specification for `\DeckBoot\BootGuard`.
pub fn build_boot_guard_task_spec(
    helper_exe_path: &str,
    enabled: bool,
    include_logon_fallback: bool,
) -> Result<BootGuardTaskSpec, HelperError> {
    let trimmed_exe = helper_exe_path.trim();
    if trimmed_exe.is_empty()
        || trimmed_exe.contains('\0')
        || trimmed_exe.contains(['"', '%'])
        || trimmed_exe.contains('\r')
        || trimmed_exe.contains('\n')
    {
        return Err(HelperError::ServiceIo {
            detail: format!(
                "invalid helper executable path for scheduled task: '{helper_exe_path}'"
            ),
        });
    }

    let mut triggers = vec![BootGuardTaskTrigger::Boot];
    if include_logon_fallback {
        triggers.push(BootGuardTaskTrigger::LogonFallback);
    }

    let spec = BootGuardTaskSpec {
        folder_path: WINDOWS_TASK_FOLDER.to_string(),
        task_name: WINDOWS_TASK_NAME.to_string(),
        full_path: WINDOWS_TASK_FULL_PATH.to_string(),
        author: "DeckBoot".to_string(),
        description:
            "DeckBoot Boot Guard: verifies DeckBoot UEFI Firmware Boot Entry priority on boot without modifying other OS bootloaders."
                .to_string(),
        principal_user_id: WINDOWS_TASK_SYSTEM_ACCOUNT.to_string(),
        run_level_highest: true,
        logon_service_account: true,
        enabled,
        // CRITICAL for Steam Deck handheld: NEVER block or terminate Boot Guard on battery!
        disallow_start_if_on_batteries: false,
        stop_if_going_on_batteries: false,
        start_when_available: true,
        allow_hard_terminate: true,
        multiple_instances_ignore_new: true,
        triggers,
        exec_path: trimmed_exe.to_string(),
        exec_arguments: "boot-guard".to_string(),
    };
    validate_boot_guard_task_spec(&spec)?;
    Ok(spec)
}

/// Validates security and Steam Deck handheld invariants on a [`BootGuardTaskSpec`].
pub fn validate_boot_guard_task_spec(spec: &BootGuardTaskSpec) -> Result<(), HelperError> {
    if spec.folder_path != WINDOWS_TASK_FOLDER
        || spec.task_name != WINDOWS_TASK_NAME
        || spec.full_path != WINDOWS_TASK_FULL_PATH
    {
        return Err(HelperError::ServiceIo {
            detail: format!(
                "scheduled task must be confined to {WINDOWS_TASK_FULL_PATH}, got {}/{}",
                spec.folder_path, spec.task_name
            ),
        });
    }
    if spec.principal_user_id != WINDOWS_TASK_SYSTEM_ACCOUNT
        || !spec.run_level_highest
        || !spec.logon_service_account
    {
        return Err(HelperError::ServiceIo {
            detail: "Boot Guard task must run as NT AUTHORITY\\SYSTEM with TASK_RUNLEVEL_HIGHEST and TASK_LOGON_SERVICE_ACCOUNT".to_string(),
        });
    }
    if spec.disallow_start_if_on_batteries || spec.stop_if_going_on_batteries {
        return Err(HelperError::ServiceIo {
            detail: "Boot Guard task must allow running on battery power (Steam Deck handheld requirement)".to_string(),
        });
    }
    if !spec.triggers.contains(&BootGuardTaskTrigger::Boot) {
        return Err(HelperError::ServiceIo {
            detail: "Boot Guard task must include a TASK_TRIGGER_BOOT trigger".to_string(),
        });
    }
    if spec.exec_arguments != "boot-guard" {
        return Err(HelperError::ServiceIo {
            detail: format!(
                "Boot Guard task arguments must be strictly 'boot-guard', got '{}'",
                spec.exec_arguments
            ),
        });
    }
    if spec.exec_path.trim().is_empty()
        || spec.exec_path.contains('\0')
        || spec.exec_path.contains(['"', '%'])
    {
        return Err(HelperError::ServiceIo {
            detail: format!("invalid scheduled task exec_path: '{}'", spec.exec_path),
        });
    }
    Ok(())
}

/// Current observed state of the Windows Task Scheduler `\DeckBoot\BootGuard` task.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskState {
    Absent,
    Registered { enabled: bool },
}

/// Concrete Task Scheduler COM operations planned by the Boot Guard task state machine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TaskLifecycleOp {
    EnsureFolder(String),
    RegisterTask(BootGuardTaskSpec),
    SetEnabled(bool),
    DeleteTask {
        folder_path: String,
        task_name: String,
    },
    DeleteFolderIfEmpty(String),
}

/// Plans Task Scheduler operations for initial install / re-install.
pub fn plan_task_install(
    helper_exe_path: &str,
    enable_boot_guard: bool,
) -> Result<(Vec<TaskLifecycleOp>, TaskState), HelperError> {
    let spec = build_boot_guard_task_spec(helper_exe_path, enable_boot_guard, false)?;
    let ops = vec![
        TaskLifecycleOp::EnsureFolder(spec.folder_path.clone()),
        TaskLifecycleOp::RegisterTask(spec),
    ];
    Ok((
        ops,
        TaskState::Registered {
            enabled: enable_boot_guard,
        },
    ))
}

/// Plans Task Scheduler operations for toggling Boot Guard on or off.
pub fn plan_task_toggle(
    current: TaskState,
    helper_exe_path: &str,
    enabled: bool,
) -> Result<(Vec<TaskLifecycleOp>, TaskState), HelperError> {
    if enabled {
        // Recreate the canonical SYSTEM task instead of trusting an existing task's action.
        return plan_task_install(helper_exe_path, true);
    }
    match current {
        TaskState::Registered { .. } => Ok((
            vec![TaskLifecycleOp::SetEnabled(enabled)],
            TaskState::Registered { enabled },
        )),
        TaskState::Absent => Ok((Vec::new(), TaskState::Absent)),
    }
}

/// Plans Task Scheduler cleanup operations on safe uninstall (delete task before folder).
#[must_use]
pub fn plan_task_uninstall(current: TaskState) -> (Vec<TaskLifecycleOp>, TaskState) {
    match current {
        TaskState::Registered { .. } => (
            vec![
                TaskLifecycleOp::DeleteTask {
                    folder_path: WINDOWS_TASK_FOLDER.to_string(),
                    task_name: WINDOWS_TASK_NAME.to_string(),
                },
                TaskLifecycleOp::DeleteFolderIfEmpty(WINDOWS_TASK_FOLDER.to_string()),
            ],
            TaskState::Absent,
        ),
        TaskState::Absent => (
            vec![TaskLifecycleOp::DeleteFolderIfEmpty(
                WINDOWS_TASK_FOLDER.to_string(),
            )],
            TaskState::Absent,
        ),
    }
}

/// Process UAC elevation state read from `GetTokenInformation(TokenElevation)`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ElevationStatus {
    Elevated,
    NotElevated,
}

/// Classifies `TOKEN_ELEVATION.TokenIsElevated` (`u32` BOOL).
#[must_use]
pub const fn classify_token_elevation(token_is_elevated: u32) -> ElevationStatus {
    if token_is_elevated != 0 {
        ElevationStatus::Elevated
    } else {
        ElevationStatus::NotElevated
    }
}

/// Strict whitelisted Windows Privileged Helper subcommands (ADR-0003).
///
/// Mirrors [`crate::HelperDispatch`] — NEVER exposes arbitrary command or path writes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WindowsCliCommand {
    Preflight,
    Status,
    Install {
        efi_source_path: String,
        enable_boot_guard: bool,
        config_path: Option<String>,
    },
    Uninstall {
        keep_snapshots: bool,
    },
    SetBootGuard {
        enabled: bool,
    },
    WriteConfig {
        config_path: String,
    },
    BootGuard {
        force: bool,
    },
    Diagnose,
    RepairSteamOs {
        confirmed: bool,
    },
    SnapshotCreate {
        reason: Option<String>,
    },
    SnapshotList,
    SnapshotRollback {
        snapshot_id: String,
        confirmed: bool,
    },
    ReadAuditLog {
        limit: Option<u32>,
    },
}

impl WindowsCliCommand {
    /// Serializes this whitelisted command into discrete argv tokens (never includes `--elevate`
    /// so an elevated relaunch cannot loop).
    #[must_use]
    pub fn to_argv(&self) -> Vec<String> {
        match self {
            Self::Preflight => vec!["preflight".to_string()],
            Self::Status => vec!["status".to_string()],
            Self::Install {
                efi_source_path,
                enable_boot_guard,
                config_path,
            } => {
                let mut out = vec![
                    "install".to_string(),
                    "--efi".to_string(),
                    efi_source_path.clone(),
                ];
                if *enable_boot_guard {
                    out.push("--enable-boot-guard".to_string());
                }
                if let Some(cfg) = config_path {
                    out.push("--config".to_string());
                    out.push(cfg.clone());
                }
                out
            }
            Self::Uninstall { keep_snapshots } => {
                let mut out = vec!["uninstall".to_string()];
                if *keep_snapshots {
                    out.push("--keep-snapshots".to_string());
                }
                out
            }
            Self::SetBootGuard { enabled } => vec![
                "set-boot-guard".to_string(),
                if *enabled { "--enable" } else { "--disable" }.to_string(),
            ],
            Self::WriteConfig { config_path } => vec![
                "write-config".to_string(),
                "--config".to_string(),
                config_path.clone(),
            ],
            Self::BootGuard { force } => {
                let mut out = vec!["boot-guard".to_string()];
                if *force {
                    out.push("--force".to_string());
                }
                out
            }
            Self::Diagnose => vec!["diagnose".to_string()],
            Self::RepairSteamOs { confirmed } => {
                let mut out = vec!["repair-steamos".to_string()];
                if *confirmed {
                    out.push("--confirm".to_string());
                }
                out
            }
            Self::SnapshotCreate { reason } => {
                let mut out = vec!["snapshot".to_string(), "create".to_string()];
                if let Some(r) = reason {
                    out.push("--reason".to_string());
                    out.push(r.clone());
                }
                out
            }
            Self::SnapshotList => vec!["snapshot".to_string(), "list".to_string()],
            Self::SnapshotRollback {
                snapshot_id,
                confirmed,
            } => {
                let mut out = vec![
                    "snapshot".to_string(),
                    "rollback".to_string(),
                    "--id".to_string(),
                    snapshot_id.clone(),
                ];
                if *confirmed {
                    out.push("--confirm".to_string());
                }
                out
            }
            Self::ReadAuditLog { limit } => {
                let mut out = vec!["audit-log".to_string()];
                if let Some(n) = limit {
                    out.push("--limit".to_string());
                    out.push(n.to_string());
                }
                out
            }
        }
    }
}

/// Parsed top-level Windows CLI action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WindowsCliAction {
    Version,
    Help,
    Run {
        command: WindowsCliCommand,
        elevate_if_needed: bool,
    },
}

/// Quotes a single Win32 argv token following Microsoft `CommandLineToArgvW` / CRT parsing rules.
///
/// Rejects NUL, CR, and LF characters so untrusted inputs cannot inject line breaks or split
/// arguments.
pub fn quote_win32_arg(arg: &str) -> Result<String, HelperError> {
    if arg.chars().any(|c| c == '\0' || c == '\r' || c == '\n') {
        return Err(HelperError::PermissionDenied {
            detail: "Win32 elevation argument contains forbidden control character".to_string(),
        });
    }
    if arg.is_empty() {
        return Ok("\"\"".to_string());
    }
    let needs_quotes = arg.chars().any(|c| c == ' ' || c == '\t' || c == '"');
    if !needs_quotes {
        return Ok(arg.to_string());
    }

    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            // Double all preceding backslashes, then escape the quote itself.
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    // Double any trailing backslashes so they don't escape the closing quote.
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    Ok(out)
}

/// Direct executable UAC relaunch plan consumed by `ShellExecuteExW("runas", ...)`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UacElevationPlan {
    pub verb: &'static str,
    pub file: String,
    pub parameters: String,
    pub argv: Vec<String>,
}

/// Builds a direct `ShellExecuteExW("runas", ...)` UAC elevation plan for a whitelisted command.
///
/// Always targets the helper executable directly (never `cmd.exe` or PowerShell) and quotes
/// every argument via [`quote_win32_arg`].
pub fn build_uac_elevation_plan(
    exe_path: &str,
    command: &WindowsCliCommand,
) -> Result<UacElevationPlan, HelperError> {
    let trimmed_exe = exe_path.trim();
    if trimmed_exe.is_empty()
        || trimmed_exe
            .chars()
            .any(|c| c == '\0' || c == '\r' || c == '\n' || c == '"')
    {
        return Err(HelperError::PermissionDenied {
            detail: format!("invalid executable path for UAC elevation: '{exe_path}'"),
        });
    }
    let argv = command.to_argv();
    let mut quoted = Vec::with_capacity(argv.len());
    for arg in &argv {
        quoted.push(quote_win32_arg(arg)?);
    }
    Ok(UacElevationPlan {
        verb: "runas",
        file: trimmed_exe.to_string(),
        parameters: quoted.join(" "),
        argv,
    })
}

/// Parses CLI arguments for the Windows Privileged Helper binary.
pub fn parse_windows_cli_args(args: &[String]) -> Result<WindowsCliAction, String> {
    if args.is_empty() || matches!(args[0].as_str(), "--version" | "-V" | "version") {
        return Ok(WindowsCliAction::Version);
    }
    if matches!(args[0].as_str(), "--help" | "-h" | "help") {
        return Ok(WindowsCliAction::Help);
    }

    let subcommand = args[0].as_str();
    let (snapshot_action, rest) = if subcommand == "snapshot" {
        let action = args
            .get(1)
            .map(String::as_str)
            .ok_or_else(|| "snapshot requires an action: create, list, or rollback".to_string())?;
        (Some(action), &args[2..])
    } else {
        (None, &args[1..])
    };

    let mut elevate_if_needed = false;
    let mut efi_source: Option<String> = None;
    let mut config_path: Option<String> = None;
    let mut enable_boot_guard = false;
    let mut keep_snapshots = false;
    let mut enable_flag = false;
    let mut disable_flag = false;
    let mut force_flag = false;
    let mut confirm_flag = false;
    let mut reason: Option<String> = None;
    let mut snapshot_id: Option<String> = None;
    let mut limit: Option<u32> = None;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--elevate" => elevate_if_needed = true,
            "--efi" => {
                i += 1;
                let val = rest
                    .get(i)
                    .ok_or_else(|| "--efi requires a file path".to_string())?;
                efi_source = Some(val.clone());
            }
            "--config" => {
                i += 1;
                let val = rest
                    .get(i)
                    .ok_or_else(|| "--config requires a file path".to_string())?;
                config_path = Some(val.clone());
            }
            "--enable-boot-guard" => enable_boot_guard = true,
            "--keep-snapshots" => keep_snapshots = true,
            "--enable" => enable_flag = true,
            "--disable" => disable_flag = true,
            "--force" => force_flag = true,
            "--confirm" => confirm_flag = true,
            "--reason" => {
                i += 1;
                let val = rest
                    .get(i)
                    .ok_or_else(|| "--reason requires a description".to_string())?;
                reason = Some(val.clone());
            }
            "--id" => {
                i += 1;
                let val = rest
                    .get(i)
                    .ok_or_else(|| "--id requires a snapshot_id".to_string())?;
                snapshot_id = Some(val.clone());
            }
            "--limit" => {
                i += 1;
                let val = rest
                    .get(i)
                    .ok_or_else(|| "--limit requires a positive integer".to_string())?;
                let parsed = val
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --limit value: {val}"))?;
                limit = Some(parsed);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }

    let command = match subcommand {
        "preflight" => WindowsCliCommand::Preflight,
        "status" => WindowsCliCommand::Status,
        "boot-guard" => WindowsCliCommand::BootGuard { force: force_flag },
        "diagnose" => WindowsCliCommand::Diagnose,
        "repair-steamos" => WindowsCliCommand::RepairSteamOs {
            confirmed: confirm_flag,
        },
        "snapshot" => match snapshot_action.unwrap_or_default() {
            "create" => WindowsCliCommand::SnapshotCreate { reason },
            "list" => WindowsCliCommand::SnapshotList,
            "rollback" => {
                let id = snapshot_id
                    .ok_or_else(|| "snapshot rollback requires --id <snapshot_id>".to_string())?;
                WindowsCliCommand::SnapshotRollback {
                    snapshot_id: id,
                    confirmed: confirm_flag,
                }
            }
            other => {
                return Err(format!(
                    "unknown snapshot action '{other}' (expected create, list, or rollback)"
                ));
            }
        },
        "audit-log" => WindowsCliCommand::ReadAuditLog { limit },
        "install" => {
            let efi_source_path =
                efi_source.ok_or_else(|| "install requires --efi <path>".to_string())?;
            WindowsCliCommand::Install {
                efi_source_path,
                enable_boot_guard,
                config_path,
            }
        }
        "uninstall" => WindowsCliCommand::Uninstall { keep_snapshots },
        "set-boot-guard" => match (enable_flag, disable_flag) {
            (true, false) => WindowsCliCommand::SetBootGuard { enabled: true },
            (false, true) => WindowsCliCommand::SetBootGuard { enabled: false },
            (true, true) => {
                return Err(
                    "set-boot-guard accepts either --enable or --disable, not both".to_string(),
                );
            }
            (false, false) => {
                return Err("set-boot-guard requires --enable or --disable".to_string());
            }
        },
        "write-config" => {
            let path =
                config_path.ok_or_else(|| "write-config requires --config <path>".to_string())?;
            WindowsCliCommand::WriteConfig { config_path: path }
        }
        other => return Err(format!("unknown subcommand: {other}")),
    };

    Ok(WindowsCliAction::Run {
        command,
        elevate_if_needed,
    })
}

/// Windows Boot Manager on the Host ESP, as discovered by DeckBoot UEFI.
pub const WINDOWS_LOADER_UEFI_PATH: &str = r"\EFI\Microsoft\Boot\bootmgfw.efi";
