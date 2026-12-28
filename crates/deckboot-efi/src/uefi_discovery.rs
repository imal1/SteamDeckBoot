//! Live UEFI firmware storage backend implementing [`DiscoveryBackend`] and [`VolumeReader`]
//! via non-exclusive `OpenProtocolAttributes::GetProtocol` access.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams, ScopedProtocol, SearchType};
use uefi::proto::ProtocolPointer;
use uefi::proto::device_path::{DevicePath, media};
use uefi::proto::loaded_image::LoadedImage;
use uefi::proto::media::block::BlockIO;
use uefi::proto::media::file::{File, FileAttribute, FileInfo, FileMode};
use uefi::proto::media::fs::SimpleFileSystem;
use uefi::proto::media::partition::{GptPartitionType, PartitionInfo, PartitionType};
use uefi::{CString16, Guid, Handle, Status, guid};

use crate::discovery::{
    DiscoveryBackend, DiscoveryOptions, DiscoveryReport, FsDirEntry, FsError, PartitionMetadata,
    PartitionTypeKind, ScanMode, SelfImageIdentity, VolumeReader, discover_targets,
};

const GPT_MICROSOFT_BASIC_DATA: Guid = guid!("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7");

/// Convenience entry point for `#6` / `#7` UEFI callers: discovers Boot Targets using the
/// requested [`ScanMode`] while automatically excluding the currently executing DeckBoot image.
#[must_use]
pub fn discover_uefi_targets(mode: ScanMode) -> DiscoveryReport {
    let options = DiscoveryOptions {
        self_image: current_self_image_identity(),
    };
    let mut backend = UefiDiscoveryBackend;
    discover_targets(&mut backend, mode, &options)
}

/// Configuration, preferences and state all require the loaded device to be
/// the unique internal GPT ESP. Never fall through to another filesystem.
pub(crate) fn verified_host_esp() -> Result<Handle, &'static str> {
    let loaded = open_protocol_get::<LoadedImage>(boot::image_handle())
        .ok()
        .and_then(|image| image.device())
        .ok_or("Cannot identify loaded volume")?;
    let volumes = UefiDiscoveryBackend
        .enumerate_volumes()
        .map_err(|_| "Cannot enumerate volumes")?;
    let mut candidates = volumes.into_iter().filter(|v| v.metadata.is_internal_esp());
    let mut host = candidates.next().ok_or("No verified internal GPT ESP")?;
    if host.handle != loaded || candidates.next().is_some() {
        return Err("Loaded volume is not the unique Host ESP");
    }
    for path in [r"\SteamOS\bootconf", r"\SteamOS\partsets"] {
        if host
            .path_exists(path)
            .map_err(|_| "Cannot exclude SteamOS slot")?
            && !host
                .metadata
                .part_label
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("esp"))
        {
            return Err("Cannot exclude SteamOS slot");
        }
    }
    if host
        .path_exists(&format!(r"\EFI\deckboot\{}", boot_config::ROLLBACK_MARKER))
        .map_err(|_| "Cannot verify rollback status")?
    {
        return Err("Rollback pending - confirm recovery in the helper");
    }
    Ok(loaded)
}

/// Live UEFI [`DiscoveryBackend`] backed by `uefi::boot` services.
///
/// Opens protocols strictly with `OpenProtocolAttributes::GetProtocol` and drops every
/// `ScopedProtocol` before returning so no disk/FS driver is disconnected and no handles
/// remain locked prior to chainloading (`#6`).
pub struct UefiDiscoveryBackend;

impl DiscoveryBackend for UefiDiscoveryBackend {
    type Volume = UefiVolumeReader;

    fn connect_all_controllers(&mut self) -> Result<usize, FsError> {
        let handles = boot::locate_handle_buffer(SearchType::AllHandles)
            .map_err(|_| FsError::Io("locate_handle_buffer(AllHandles) failed"))?;
        let mut connected = 0usize;
        for &handle in handles.iter() {
            if boot::connect_controller(handle, &[], None, true).is_ok() {
                connected += 1;
            }
        }
        Ok(connected)
    }

    fn enumerate_volumes(&mut self) -> Result<Vec<Self::Volume>, FsError> {
        let handles = boot::locate_handle_buffer(SearchType::from_proto::<SimpleFileSystem>())
            .map_err(|_| FsError::Io("locate_handle_buffer(SimpleFileSystem) failed"))?;

        let mut volumes = Vec::new();
        for &handle in handles.iter() {
            // Skip empty removable slots (e.g., empty microSD reader) before probing FAT.
            if let Ok(blk) = open_protocol_get::<BlockIO>(handle)
                && !blk.media().is_media_present()
            {
                continue;
            }
            let metadata = read_partition_metadata(handle);
            volumes.push(UefiVolumeReader { handle, metadata });
        }
        Ok(volumes)
    }
}

/// Read-only UEFI filesystem handle wrapper that opens `SimpleFileSystem` on demand with
/// `GetProtocol` and drops the `ScopedProtocol` before every method returns.
pub struct UefiVolumeReader {
    handle: Handle,
    metadata: PartitionMetadata,
}

impl VolumeReader for UefiVolumeReader {
    fn metadata(&self) -> &PartitionMetadata {
        &self.metadata
    }

    fn read_dir(&mut self, dir_path: &str) -> Result<Vec<FsDirEntry>, FsError> {
        let mut sfs = open_protocol_get::<SimpleFileSystem>(self.handle)
            .map_err(|_| FsError::Io("failed to open SimpleFileSystem"))?;
        let mut root = sfs
            .open_volume()
            .map_err(|_| FsError::Io("SimpleFileSystem::open_volume failed"))?;

        let mut dir = if is_root_path(dir_path) {
            root
        } else {
            let path16 = to_uefi_cstr16(dir_path)?;
            let handle = root
                .open(&path16, FileMode::Read, FileAttribute::empty())
                .map_err(map_uefi_open_error)?;
            handle
                .into_directory()
                .ok_or(FsError::Io("path is not a directory"))?
        };

        dir.reset_entry_readout()
            .map_err(|_| FsError::Io("Directory::reset_entry_readout failed"))?;

        let mut entries = Vec::new();
        loop {
            match dir.read_entry_boxed() {
                Ok(Some(info)) => {
                    let name = info.file_name().to_string();
                    if name == "." || name == ".." {
                        continue;
                    }
                    entries.push(FsDirEntry {
                        name,
                        is_dir: info.is_directory(),
                        file_size: info.file_size(),
                    });
                }
                Ok(None) => break,
                Err(_) => return Err(FsError::Io("Directory::read_entry_boxed failed")),
            }
        }
        Ok(entries)
    }

    fn read_file_range(
        &mut self,
        file_path: &str,
        offset: u64,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FsError> {
        if max_bytes == 0 {
            return Ok(Vec::new());
        }
        let path16 = to_uefi_cstr16(file_path)?;
        let mut sfs = open_protocol_get::<SimpleFileSystem>(self.handle)
            .map_err(|_| FsError::Io("failed to open SimpleFileSystem"))?;
        let mut root = sfs
            .open_volume()
            .map_err(|_| FsError::Io("SimpleFileSystem::open_volume failed"))?;
        let handle = root
            .open(&path16, FileMode::Read, FileAttribute::empty())
            .map_err(map_uefi_open_error)?;
        let mut file = handle
            .into_regular_file()
            .ok_or(FsError::Io("path is not a regular file"))?;

        if let Ok(info) = file.get_boxed_info::<FileInfo>() {
            let file_size = info.file_size();
            if offset >= file_size {
                return Ok(Vec::new());
            }
        }

        if offset > 0 {
            file.set_position(offset)
                .map_err(|_| FsError::Io("RegularFile::set_position failed"))?;
        }

        let mut buf = vec![0u8; max_bytes];
        let mut total_read = 0usize;
        while total_read < max_bytes {
            let n = file
                .read(&mut buf[total_read..])
                .map_err(|_| FsError::Io("RegularFile::read failed"))?;
            if n == 0 {
                break;
            }
            total_read += n;
        }
        buf.truncate(total_read);
        Ok(buf)
    }

    fn path_exists(&mut self, path: &str) -> Result<bool, FsError> {
        if is_root_path(path) {
            return Ok(true);
        }
        let path16 = to_uefi_cstr16(path)?;
        let mut sfs = open_protocol_get::<SimpleFileSystem>(self.handle)
            .map_err(|_| FsError::Io("failed to open SimpleFileSystem"))?;
        let mut root = sfs
            .open_volume()
            .map_err(|_| FsError::Io("SimpleFileSystem::open_volume failed"))?;
        match root.open(&path16, FileMode::Read, FileAttribute::empty()) {
            Ok(_handle) => Ok(true),
            Err(err) if err.status() == Status::NOT_FOUND => Ok(false),
            Err(_) => Err(FsError::Io("Directory::open failed during path_exists")),
        }
    }
}

/// Identifies the currently running DeckBoot EFI image via `EFI_LOADED_IMAGE_PROTOCOL`
/// so self-chainloading is excluded without hiding unrelated external `BOOTX64.EFI` media.
#[must_use]
pub fn current_self_image_identity() -> Option<SelfImageIdentity> {
    let loaded = open_protocol_get::<LoadedImage>(boot::image_handle()).ok()?;
    let device_handle = loaded.device()?;

    let mut part_uuid = None;
    if let Ok(pinfo) = open_protocol_get::<PartitionInfo>(device_handle)
        && let Some(gpt) = pinfo.gpt_partition_entry()
    {
        let uuid = gpt.unique_partition_guid;
        part_uuid = Some(uuid.to_bytes());
    }

    let device_path_bytes = open_protocol_get::<DevicePath>(device_handle)
        .ok()
        .map(|dp| dp.as_bytes().to_vec())
        .unwrap_or_default();

    let file_path = loaded.file_path().and_then(extract_file_path_string)?;
    Some(SelfImageIdentity {
        part_uuid,
        device_path_bytes,
        file_path,
    })
}

fn read_partition_metadata(handle: Handle) -> PartitionMetadata {
    let mut meta = PartitionMetadata::default();

    if let Ok(dp) = open_protocol_get::<DevicePath>(handle) {
        meta.device_path_bytes = dp.as_bytes().to_vec();
        let rendered = format!("{dp}");
        if !rendered.is_empty() {
            meta.device_path_text = Some(rendered);
        }
    }

    if let Ok(blk) = open_protocol_get::<BlockIO>(handle) {
        meta.is_removable = Some(blk.media().is_removable_media());
    }

    if let Ok(pinfo) = open_protocol_get::<PartitionInfo>(handle) {
        if let Some(gpt) = pinfo.gpt_partition_entry() {
            // Copy every field from `#[repr(C, packed)] GptPartitionEntry` by value (Rust 2024).
            let part_type = gpt.partition_type_guid;
            let unique_guid = gpt.unique_partition_guid;
            let starting_lba = gpt.starting_lba;
            let num_blocks = gpt.num_blocks();
            let raw_name: [u16; 36] = gpt.partition_name;

            meta.part_uuid = Some(unique_guid.to_bytes());
            meta.part_label = decode_utf16_nul_trimmed(&raw_name);
            meta.partition_start = Some(starting_lba);
            meta.partition_size = num_blocks;
            meta.partition_type = if part_type == GptPartitionType::EFI_SYSTEM_PARTITION {
                PartitionTypeKind::EfiSystem
            } else if part_type.0 == GPT_MICROSOFT_BASIC_DATA {
                PartitionTypeKind::MicrosoftBasicData
            } else {
                PartitionTypeKind::Other(part_type.0.to_bytes())
            };
        } else if pinfo.partition_type() == PartitionType::MBR {
            meta.partition_type = if pinfo.is_system() {
                PartitionTypeKind::EfiSystem
            } else {
                PartitionTypeKind::Mbr
            };
        }
    }

    meta
}

fn open_protocol_get<P: ProtocolPointer + ?Sized>(
    handle: Handle,
) -> uefi::Result<ScopedProtocol<P>> {
    let params = OpenProtocolParams {
        handle,
        agent: boot::image_handle(),
        controller: None,
    };
    // SAFETY: `OpenProtocolAttributes::GetProtocol` does not disconnect firmware drivers
    // attached `ByDriver` and never acquires exclusive ownership. UEFI boot services run
    // single-threaded, discovery never calls `ExitBootServices`, and every `ScopedProtocol<P>`
    // is dropped before returning so no aliased `&mut P` reference can coexist and no
    // handles remain open prior to chainloading.
    unsafe { boot::open_protocol::<P>(params, OpenProtocolAttributes::GetProtocol) }
}

fn decode_utf16_nul_trimmed(units: &[u16]) -> Option<String> {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    let decoded: String = char::decode_utf16(units[..end].iter().copied())
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(String::from(trimmed))
    }
}

fn extract_file_path_string(dp: &DevicePath) -> Option<String> {
    let mut joined = String::new();
    for node in dp.node_iter() {
        let Ok(fp): Result<&media::FilePath, _> = node.try_into() else {
            continue;
        };
        if let Ok(cstr) = fp.path_name().to_cstring16() {
            let seg = cstr.to_string();
            let trimmed = seg.trim_matches(['\\', '/']);
            if !trimmed.is_empty() {
                joined.push('\\');
                joined.push_str(trimmed);
            }
        }
    }
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

fn is_root_path(path: &str) -> bool {
    path.trim_matches(['\\', '/']).is_empty()
}

fn to_uefi_cstr16(path: &str) -> Result<CString16, FsError> {
    let trimmed = path.trim_start_matches(['\\', '/']);
    let mut normalized = String::with_capacity(trimmed.len() + 1);
    normalized.push('\\');
    for ch in trimmed.chars() {
        normalized.push(if ch == '/' { '\\' } else { ch });
    }
    CString16::try_from(normalized.as_str()).map_err(|_| FsError::Io("invalid UCS-2 path"))
}

fn map_uefi_open_error(err: uefi::Error) -> FsError {
    if err.status() == Status::NOT_FOUND {
        FsError::NotFound
    } else {
        FsError::Io("Directory::open failed")
    }
}
