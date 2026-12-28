//! Native Windows GPT Host ESP discovery using `FindFirstVolumeW` / `FindNextVolumeW` and
//! `DeviceIoControl(IOCTL_DISK_GET_PARTITION_INFO_EX)` — zero drive-letter pollution.

use std::ffi::c_void;
use std::fs;
use std::io::Read;
use std::mem::size_of;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, GetLastError, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, FindFirstVolumeW,
    FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW,
    OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    DISK_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_GET_PARTITION_INFO_EX,
    PARTITION_INFORMATION_EX, PARTITION_STYLE_GPT,
};
use windows::Win32::System::SystemServices::FILE_READ_ONLY_VOLUME;
use windows_core::{GUID, PCWSTR};

use crate::model::{HelperError, HostEspCandidate, MAX_EFI_BYTES};
use crate::traits::HostProbe;
use crate::windows::privilege::OwnedHandle;
use crate::windows_logic::{
    DEFAULT_SECTOR_BYTES, RawWindowsVolumeInfo, select_windows_esp_candidates, to_wide_nul,
    volume_device_open_path,
};

/// Standard GPT EFI System Partition (ESP) Type GUID (`c12a7328-f81f-11d2-ba4b-00a0c93ec93b`).
///
/// Defined explicitly because `windows 0.101.0` does not export `PARTITION_SYSTEM_GUID`.
pub const PARTITION_SYSTEM_GUID: GUID = GUID::from_u128(0xc12a7328_f81f_11d2_ba4b_00a0c93ec93b);

struct VolumeFindGuard(HANDLE);

impl Drop for VolumeFindGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: `self.0` is an owned volume search handle from `FindFirstVolumeW`.
            unsafe {
                let _ = FindVolumeClose(self.0);
            }
        }
    }
}

/// Native Windows [`HostProbe`] discovering the internal GPT Host ESP via Volume GUID paths
/// (`\\?\Volume{GUID}\`) without assigning drive letters.
#[derive(Clone, Debug, Default)]
pub struct WindowsEspProbe;

impl WindowsEspProbe {
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl HostProbe for WindowsEspProbe {
    fn probe_esp_candidates(&self) -> Result<Vec<HostEspCandidate>, HelperError> {
        let raw_volumes = enumerate_windows_volumes()?;
        Ok(select_windows_esp_candidates(&raw_volumes))
    }

    fn read_source_efi(&self, source_path: &str) -> Result<Vec<u8>, HelperError> {
        if source_path.trim().is_empty() {
            return Err(HelperError::InvalidEfiImage {
                detail: "efi_source_path must not be empty".to_string(),
            });
        }
        let path = Path::new(source_path);
        let meta = fs::metadata(path).map_err(|e| HelperError::InvalidEfiImage {
            detail: format!("cannot inspect source EFI '{}': {e}", path.display()),
        })?;
        if !meta.is_file() {
            return Err(HelperError::InvalidEfiImage {
                detail: format!("source EFI '{}' is not a regular file", path.display()),
            });
        }
        if meta.len() > MAX_EFI_BYTES as u64 {
            return Err(HelperError::InvalidEfiImage {
                detail: format!(
                    "source EFI '{}' exceeds maximum allowed size ({} > {MAX_EFI_BYTES} bytes)",
                    path.display(),
                    meta.len()
                ),
            });
        }
        let mut file = fs::File::open(path).map_err(|e| HelperError::InvalidEfiImage {
            detail: format!("cannot open source EFI '{}': {e}", path.display()),
        })?;
        let mut buf = Vec::with_capacity(meta.len() as usize);
        file.by_ref()
            .take((MAX_EFI_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|e| HelperError::InvalidEfiImage {
                detail: format!("cannot read source EFI '{}': {e}", path.display()),
            })?;
        Ok(buf)
    }
}

fn enumerate_windows_volumes() -> Result<Vec<RawWindowsVolumeInfo>, HelperError> {
    let mut name_buf = [0u16; 1024];
    // SAFETY: `name_buf` is a writable UTF-16 buffer for `FindFirstVolumeW`.
    let handle =
        unsafe { FindFirstVolumeW(&mut name_buf) }.map_err(|e| HelperError::StorageIo {
            detail: format!("FindFirstVolumeW failed: {e}"),
        })?;
    let _guard = VolumeFindGuard(handle);

    let mut volumes = Vec::new();
    loop {
        let vol_path = decode_utf16_until_nul(&name_buf);
        if let Some(info) = inspect_windows_volume(&vol_path) {
            volumes.push(info);
        }

        name_buf.fill(0);
        // SAFETY: `handle` is an active volume search handle and `name_buf` is writable.
        if let Err(e) = unsafe { FindNextVolumeW(handle, &mut name_buf) } {
            // SAFETY: `GetLastError` inspects the termination reason for `FindNextVolumeW`.
            if unsafe { GetLastError() } == ERROR_NO_MORE_FILES {
                break;
            }
            return Err(HelperError::StorageIo {
                detail: format!("FindNextVolumeW failed: {e}"),
            });
        }
    }

    Ok(volumes)
}

fn inspect_windows_volume(vol_path: &str) -> Option<RawWindowsVolumeInfo> {
    let device_open_path = volume_device_open_path(vol_path).ok()?;
    let open_wide = to_wide_nul(&device_open_path).ok()?;

    // SAFETY: Opening volume device with desired access `0` permits metadata IOCTLs cleanly.
    let raw_handle = unsafe {
        CreateFileW(
            PCWSTR(open_wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .ok()?;
    let dev_handle = OwnedHandle::new(raw_handle);

    let mut part_info = PARTITION_INFORMATION_EX::default();
    let mut bytes_returned = 0u32;
    // SAFETY: `dev_handle` is a valid volume handle and `part_info` is writable for `size_of::<PARTITION_INFORMATION_EX>()`.
    let ioctl_ok = unsafe {
        DeviceIoControl(
            dev_handle.raw(),
            IOCTL_DISK_GET_PARTITION_INFO_EX,
            None,
            0,
            Some((&mut part_info as *mut PARTITION_INFORMATION_EX).cast::<c_void>()),
            size_of::<PARTITION_INFORMATION_EX>() as u32,
            Some(&mut bytes_returned),
            None,
        )
    }
    .is_ok();
    if !ioctl_ok {
        return None;
    }

    let is_gpt = part_info.PartitionStyle == PARTITION_STYLE_GPT;
    if !is_gpt {
        return Some(RawWindowsVolumeInfo {
            volume_guid_path: vol_path.to_string(),
            is_gpt: false,
            partition_type_guid: None,
            partition_guid: None,
            partition_name: None,
            partition_number: part_info.PartitionNumber,
            starting_offset_bytes: part_info.StartingOffset.max(0) as u64,
            partition_length_bytes: part_info.PartitionLength.max(0) as u64,
            bytes_per_sector: DEFAULT_SECTOR_BYTES,
            free_bytes: 0,
            total_bytes: 0,
            read_only: false,
            drive_type: None,
        });
    }

    // SAFETY: `PartitionStyle == PARTITION_STYLE_GPT`, so the `Gpt` union variant is active.
    let gpt = unsafe { part_info.Anonymous.Gpt };
    let partition_type_guid = Some(format_windows_guid(&gpt.PartitionType));
    let partition_guid = Some(format_windows_guid(&gpt.PartitionId));
    let gpt_name = decode_utf16_until_nul(&gpt.Name);
    let partition_name = if gpt_name.trim().is_empty() {
        None
    } else {
        Some(gpt_name)
    };

    // Query sector size if available (only strictly needed for ESP candidates).
    let bytes_per_sector = if gpt.PartitionType == PARTITION_SYSTEM_GUID {
        query_bytes_per_sector(dev_handle.raw()).unwrap_or(DEFAULT_SECTOR_BYTES)
    } else {
        DEFAULT_SECTOR_BYTES
    };

    let vol_wide = to_wide_nul(vol_path).ok()?;
    let (free_bytes, total_bytes) = query_volume_space(&vol_wide).unwrap_or((0, 0));
    let read_only = query_volume_read_only(&vol_wide).unwrap_or(false);
    // SAFETY: `vol_wide` is a valid NUL-terminated Volume GUID path ending with `\`.
    let drive_type = Some(unsafe { GetDriveTypeW(PCWSTR(vol_wide.as_ptr())) });

    Some(RawWindowsVolumeInfo {
        volume_guid_path: vol_path.to_string(),
        is_gpt: true,
        partition_type_guid,
        partition_guid,
        partition_name,
        partition_number: part_info.PartitionNumber,
        starting_offset_bytes: part_info.StartingOffset.max(0) as u64,
        partition_length_bytes: part_info.PartitionLength.max(0) as u64,
        bytes_per_sector,
        free_bytes,
        total_bytes,
        read_only,
        drive_type,
    })
}

fn query_bytes_per_sector(handle: HANDLE) -> Option<u32> {
    let mut geom = DISK_GEOMETRY_EX::default();
    let mut returned = 0u32;
    // SAFETY: `handle` is an open volume device handle and `geom` is writable.
    unsafe {
        DeviceIoControl(
            handle,
            IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
            None,
            0,
            Some((&mut geom as *mut DISK_GEOMETRY_EX).cast::<c_void>()),
            size_of::<DISK_GEOMETRY_EX>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .ok()?;
    let bps = geom.Geometry.BytesPerSector;
    if bps > 0 { Some(bps) } else { None }
}

fn query_volume_space(vol_wide: &[u16]) -> Option<(u64, u64)> {
    let mut free_avail = 0u64;
    let mut total_bytes = 0u64;
    // SAFETY: `vol_wide` is NUL-terminated and output pointers are valid `u64` references.
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(vol_wide.as_ptr()),
            Some(&mut free_avail),
            Some(&mut total_bytes),
            None,
        )
    }
    .ok()?;
    Some((free_avail, total_bytes))
}

fn query_volume_read_only(vol_wide: &[u16]) -> Option<bool> {
    let mut fs_flags = 0u32;
    // SAFETY: `vol_wide` is NUL-terminated; omitting optional name buffers is documented by Win32.
    unsafe {
        GetVolumeInformationW(
            PCWSTR(vol_wide.as_ptr()),
            None,
            None,
            None,
            Some(&mut fs_flags),
            None,
        )
    }
    .ok()?;
    Some((fs_flags & FILE_READ_ONLY_VOLUME) != 0)
}

fn format_windows_guid(guid: &GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        guid.data1,
        guid.data2,
        guid.data3,
        guid.data4[0],
        guid.data4[1],
        guid.data4[2],
        guid.data4[3],
        guid.data4[4],
        guid.data4[5],
        guid.data4[6],
        guid.data4[7]
    )
}

fn decode_utf16_until_nul(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}
