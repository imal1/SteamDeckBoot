//! Native Windows GPT Host ESP discovery using `FindFirstVolumeW` / `FindNextVolumeW` and
//! `DeviceIoControl(IOCTL_DISK_GET_PARTITION_INFO_EX)` — zero drive-letter pollution.

use std::ffi::c_void;
use std::fs;
use std::io::Read;
use std::mem::size_of;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, GENERIC_READ, GetLastError, HANDLE};
use windows::Win32::Storage::FileSystem::{
    BusTypeAta, BusTypeMmc, BusTypeNvme, BusTypeSata, CreateFileW, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetVolumeInformationW, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    DISK_GEOMETRY_EX, DRIVE_LAYOUT_INFORMATION_EX, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
    IOCTL_DISK_GET_DRIVE_LAYOUT_EX, IOCTL_DISK_GET_PARTITION_INFO_EX,
    IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_QUERY_PROPERTY, PARTITION_INFORMATION_EX,
    PARTITION_STYLE_GPT, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR, STORAGE_DEVICE_NUMBER,
    STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
};
use windows::Win32::System::SystemServices::FILE_READ_ONLY_VOLUME;
use windows_core::{GUID, PCWSTR};

use crate::model::{HelperError, HostEspCandidate, MAX_EFI_BYTES};
use crate::traits::HostProbe;
use crate::windows::privilege::OwnedHandle;
use crate::windows_logic::{
    DEFAULT_SECTOR_BYTES, RawWindowsVolumeInfo, to_wide_nul, volume_device_open_path,
    windows_probe_candidates,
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
        Ok(windows_probe_candidates(&raw_volumes))
    }

    fn read_source_efi(&self, source_path: &str) -> Result<Vec<u8>, HelperError> {
        if source_path.trim().is_empty() {
            return Err(HelperError::InvalidEfiImage {
                detail: "efi_source_path must not be empty".to_string(),
            });
        }
        let path = Path::new(source_path);
        crate::audit::check_private_path(path)?;
        let mut file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
            .map_err(|e| HelperError::InvalidEfiImage {
                detail: format!("cannot open source EFI '{}': {e}", path.display()),
            })?;
        let meta = file.metadata().map_err(|e| HelperError::InvalidEfiImage {
            detail: format!("cannot inspect source EFI '{}': {e}", path.display()),
        })?;
        if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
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
    let (disk, sector_bytes, esp_id) =
        internal_system_disk().ok_or_else(|| HelperError::HostEspInvalid {
            detail: "could not verify a non-removable internal Windows system disk".to_string(),
        })?;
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
        if let Some(info) = inspect_windows_volume(&vol_path, disk, sector_bytes, esp_id) {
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

fn open_metadata_device(path: &str, access: u32) -> Option<OwnedHandle> {
    let open_wide = to_wide_nul(path).ok()?;
    // SAFETY: The path is NUL-terminated. Physical layout requires read access.
    let raw_handle = unsafe {
        CreateFileW(
            PCWSTR(open_wide.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .ok()?;
    Some(OwnedHandle::new(raw_handle))
}

fn disk_number(handle: HANDLE) -> Option<u32> {
    let mut id = STORAGE_DEVICE_NUMBER::default();
    let mut returned = 0u32;
    // SAFETY: The owned device remains open and the buffer covers the full structure.
    unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            None,
            0,
            Some((&raw mut id).cast()),
            size_of::<STORAGE_DEVICE_NUMBER>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .ok()?;
    (returned as usize == size_of::<STORAGE_DEVICE_NUMBER>() && id.DeviceNumber != u32::MAX)
        .then_some(id.DeviceNumber)
}

// Check the physical GPT before relying on volume enumeration. An ESP may be
// hidden, offline or unopenable and therefore missing from FindFirstVolume.
fn system_esp_id(handle: HANDLE) -> Option<GUID> {
    let mut buffer = vec![0u8; 128 * 1024];
    let mut returned = 0;
    // SAFETY: the whole output range remains writable for the duration of the IOCTL.
    unsafe {
        DeviceIoControl(
            handle,
            IOCTL_DISK_GET_DRIVE_LAYOUT_EX,
            None,
            0,
            Some(buffer.as_mut_ptr().cast()),
            buffer.len() as u32,
            Some(&mut returned),
            None,
        )
    }
    .ok()?;
    let raw = buffer.get(..returned as usize)?;
    if raw.len() < size_of::<DRIVE_LAYOUT_INFORMATION_EX>() {
        return None;
    }
    // SAFETY: checked fixed header including the first entry. Variable entries below
    // are individually bounds-checked and loaded with unaligned reads.
    let layout = unsafe {
        raw.as_ptr()
            .cast::<DRIVE_LAYOUT_INFORMATION_EX>()
            .read_unaligned()
    };
    if layout.PartitionStyle != PARTITION_STYLE_GPT.0 as u32 {
        return None;
    }
    let mut entries = raw[std::mem::offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry)..]
        .as_chunks::<{ size_of::<PARTITION_INFORMATION_EX>() }>()
        .0
        .iter();
    let mut esp = None;
    for _ in 0..layout.PartitionCount {
        let entry = entries.next()?;
        // SAFETY: chunks_exact guarantees a complete partition entry.
        let part = unsafe {
            entry
                .as_ptr()
                .cast::<PARTITION_INFORMATION_EX>()
                .read_unaligned()
        };
        if part.PartitionStyle != PARTITION_STYLE_GPT {
            return None;
        }
        // SAFETY: verified GPT union discriminator.
        let gpt = unsafe { part.Anonymous.Gpt };
        if gpt.PartitionType == PARTITION_SYSTEM_GUID && esp.replace(gpt.PartitionId).is_some() {
            return None;
        }
    }
    esp
}

fn internal_system_disk() -> Option<(u32, u32, GUID)> {
    use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
    let mut dir = [0u16; 512];
    // SAFETY: Windows writes to the bounded local buffer.
    let count = unsafe { GetSystemWindowsDirectoryW(Some(&mut dir)) } as usize;
    if !(3..dir.len()).contains(&count) || dir[1..3] != [b':' as u16, b'\\' as u16] {
        return None;
    }
    let drive = char::from_u32(u32::from(dir[0])).filter(char::is_ascii_alphabetic)?;
    let system = open_metadata_device(&format!(r"\\.\{drive}:"), 0)?;
    let number = disk_number(system.raw())?;
    let disk = open_metadata_device(&format!(r"\\.\PhysicalDrive{number}"), GENERIC_READ.0)?;
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut returned = 0u32;
    let mut buffer = [0u8; 4096];
    // SAFETY: query and variable-length output remain allocated throughout the IOCTL.
    unsafe {
        DeviceIoControl(
            disk.raw(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const query).cast()),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(buffer.as_mut_ptr().cast()),
            buffer.len() as u32,
            Some(&mut returned),
            None,
        )
    }
    .ok()?;
    if (returned as usize) < size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return None;
    }
    // SAFETY: The returned buffer covers the fixed descriptor and may be unaligned.
    let descriptor = unsafe {
        buffer
            .as_ptr()
            .cast::<STORAGE_DEVICE_DESCRIPTOR>()
            .read_unaligned()
    };
    if descriptor.RemovableMedia != 0
        || ![BusTypeNvme, BusTypeMmc, BusTypeSata, BusTypeAta].contains(&descriptor.BusType)
    {
        return None;
    }
    Some((
        number,
        query_bytes_per_sector(disk.raw())?,
        system_esp_id(disk.raw())?,
    ))
}

fn inspect_windows_volume(
    vol_path: &str,
    system_disk: u32,
    bytes_per_sector: u32,
    esp_id: GUID,
) -> Option<RawWindowsVolumeInfo> {
    let device_open_path = volume_device_open_path(vol_path).ok()?;
    let dev_handle = open_metadata_device(&device_open_path, 0)?;
    if disk_number(dev_handle.raw())? != system_disk {
        return None;
    }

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
    if !ioctl_ok || (bytes_returned as usize) < size_of::<PARTITION_INFORMATION_EX>() {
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
    if gpt.PartitionType == PARTITION_SYSTEM_GUID && gpt.PartitionId != esp_id {
        return None;
    }
    let partition_type_guid = Some(format_windows_guid(&gpt.PartitionType));
    let partition_guid = Some(format_windows_guid(&gpt.PartitionId));
    let gpt_name = decode_utf16_until_nul(&gpt.Name);
    let partition_name = if gpt_name.trim().is_empty() {
        None
    } else {
        Some(gpt_name)
    };

    let vol_wide = to_wide_nul(vol_path).ok()?;
    let (free_bytes, total_bytes) = query_volume_space(&vol_wide).unwrap_or((0, 0));
    let read_only = query_volume_read_only(&vol_wide).unwrap_or(true);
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
