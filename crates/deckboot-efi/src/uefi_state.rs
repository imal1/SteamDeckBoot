//! Live UEFI Host ESP persistence backend for `\EFI\deckboot\state.bin` (`#8`, ADR-0007).
//!
//! Strictly uses low-level `SimpleFileSystem` + `RegularFile` (`FileMode::CreateReadWrite`,
//! `set_position(0)`, single 128-byte `write`, `flush`) instead of `uefi::fs::FileSystem::write`
//! (which deletes before recreating). Performs **zero UEFI NVRAM writes** and drops all
//! `ScopedProtocol` handles before returning so no filesystem handles remain open prior to
//! `LoadImage`/`StartImage`.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use boot_config::{STATE_BIN_SIZE, UEFI_CONFIG_PATH, UEFI_STATE_PATH};
use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams, ScopedProtocol, SearchType};
use uefi::proto::ProtocolPointer;
use uefi::proto::loaded_image::LoadedImage;
use uefi::proto::media::block::BlockIO;
use uefi::proto::media::file::{Directory, File, FileAttribute, FileInfo, FileMode};
use uefi::proto::media::fs::SimpleFileSystem;
use uefi::proto::media::partition::{GptPartitionType, PartitionInfo};
use uefi::{CString16, Handle, Status};

use crate::loop_guard::{StateBackendError, StateFileBackend, StateFileRead};

/// Cap on bytes read from `state.bin` so corrupt oversized files fail fast without OOM.
const MAX_STATE_READ_BYTES: usize = 512;
const UEFI_EFI_DIR: &str = "\\EFI";
const UEFI_DECKBOOT_DIR: &str = "\\EFI\\deckboot";

/// Host-ESP-only [`StateFileBackend`] implementation over `uefi 0.42.0` `SimpleFileSystem`.
#[derive(Debug, Default)]
pub struct UefiStateFileBackend {
    esp_handle: Option<Handle>,
}

impl UefiStateFileBackend {
    #[must_use]
    pub const fn new() -> Self {
        Self { esp_handle: None }
    }

    fn resolve_esp_handle(&mut self) -> Result<Handle, StateBackendError> {
        if let Some(handle) = self.esp_handle {
            return Ok(handle);
        }
        let handle = find_host_esp_handle().ok_or(StateBackendError::NoEspVolume)?;
        self.esp_handle = Some(handle);
        Ok(handle)
    }
}

impl StateFileBackend for UefiStateFileBackend {
    fn read_state_file(&mut self) -> Result<StateFileRead, StateBackendError> {
        let esp_handle = self.resolve_esp_handle()?;
        let path16 = to_cstr16(UEFI_STATE_PATH)?;

        let mut sfs = open_protocol_get::<SimpleFileSystem>(esp_handle)
            .map_err(|err| map_uefi_state_err("open SimpleFileSystem", err.status()))?;
        let mut root = sfs
            .open_volume()
            .map_err(|err| map_uefi_state_err("open_volume", err.status()))?;

        let file_handle = match root.open(&path16, FileMode::Read, FileAttribute::empty()) {
            Ok(fh) => fh,
            Err(err) if err.status() == Status::NOT_FOUND => return Ok(StateFileRead::Missing),
            Err(err) => return Err(map_uefi_state_err("open state.bin (read)", err.status())),
        };
        let Some(mut file) = file_handle.into_regular_file() else {
            return Err(StateBackendError::Io(String::from(
                "state.bin is not a regular file",
            )));
        };

        let mut out = Vec::with_capacity(STATE_BIN_SIZE);
        let mut buf = vec![0u8; MAX_STATE_READ_BYTES];
        loop {
            let remaining = MAX_STATE_READ_BYTES.saturating_sub(out.len());
            if remaining == 0 {
                break;
            }
            match file.read(&mut buf[..remaining]) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(err) => return Err(map_uefi_state_err("read state.bin", err.status())),
            }
        }

        Ok(StateFileRead::Present(out))
    }

    fn write_state_file(&mut self, bytes: &[u8; STATE_BIN_SIZE]) -> Result<(), StateBackendError> {
        let esp_handle = self.resolve_esp_handle()?;

        if let Ok(blk) = open_protocol_get::<BlockIO>(esp_handle)
            && blk.media().is_read_only()
        {
            return Err(StateBackendError::ReadOnly);
        }

        let path16 = to_cstr16(UEFI_STATE_PATH)?;
        let mut sfs = open_protocol_get::<SimpleFileSystem>(esp_handle)
            .map_err(|err| map_uefi_state_err("open SimpleFileSystem", err.status()))?;
        let mut root = sfs
            .open_volume()
            .map_err(|err| map_uefi_state_err("open_volume", err.status()))?;

        ensure_directory_exists(&mut root, UEFI_EFI_DIR)?;
        ensure_directory_exists(&mut root, UEFI_DECKBOOT_DIR)?;

        // Open or create \EFI\deckboot\state.bin without deleting existing valid 128-byte file.
        let file_handle = root
            .open(&path16, FileMode::CreateReadWrite, FileAttribute::empty())
            .map_err(|err| map_uefi_state_err("open state.bin (CreateReadWrite)", err.status()))?;
        let mut file = file_handle.into_regular_file().ok_or_else(|| {
            StateBackendError::Io(String::from("state.bin is not a regular file"))
        })?;

        let existing_size = file
            .get_boxed_info::<FileInfo>()
            .map(|info| info.file_size())
            .unwrap_or(0);

        if existing_size != 0 && existing_size != STATE_BIN_SIZE as u64 {
            // Existing file has a corrupt non-128-byte size; UEFI has no truncate(), so
            // delete and recreate cleanly before writing the canonical 128-byte record.
            file.delete()
                .map_err(|err| map_uefi_state_err("delete corrupt state.bin", err.status()))?;
            let recreated = root
                .open(&path16, FileMode::CreateReadWrite, FileAttribute::empty())
                .map_err(|err| map_uefi_state_err("recreate state.bin", err.status()))?;
            file = recreated.into_regular_file().ok_or_else(|| {
                StateBackendError::Io(String::from("recreated state.bin is not a regular file"))
            })?;
        }

        // In-place single-sector overwrite at offset 0 followed by flush().
        file.set_position(0)
            .map_err(|err| map_uefi_state_err("set_position(0) state.bin", err.status()))?;
        file.write(bytes)
            .map_err(|err| map_uefi_state_err("write 128B state.bin", err.status()))?;
        file.flush()
            .map_err(|err| map_uefi_state_err("flush state.bin", err.status()))?;

        Ok(())
    }
}

fn ensure_directory_exists(root: &mut Directory, path: &str) -> Result<(), StateBackendError> {
    let dir16 = to_cstr16(path)?;
    match root.open(&dir16, FileMode::Read, FileAttribute::empty()) {
        Ok(_existing) => Ok(()),
        Err(err) if err.status() == Status::NOT_FOUND => {
            let _created = root
                .open(&dir16, FileMode::CreateReadWrite, FileAttribute::DIRECTORY)
                .map_err(|e| map_uefi_state_err("create state directory", e.status()))?;
            Ok(())
        }
        Err(err) => Err(map_uefi_state_err("inspect state directory", err.status())),
    }
}

fn find_host_esp_handle() -> Option<Handle> {
    // 1. Prefer the exact volume DeckBoot itself was booted from (unless it is an A/B slot EFI).
    if let Ok(loaded) = open_protocol_get::<LoadedImage>(boot::image_handle())
        && let Some(dev_handle) = loaded.device()
        && !is_ab_slot_efi_partition(dev_handle)
        && open_protocol_get::<SimpleFileSystem>(dev_handle).is_ok()
    {
        return Some(dev_handle);
    }

    // 2. Fallback: scan SimpleFileSystem handles for a GPT EFI System Partition carrying
    //    \EFI\deckboot\deckboot.toml or \EFI\deckboot, strictly excluding A/B Slot EFIs.
    let handles = boot::locate_handle_buffer(SearchType::from_proto::<SimpleFileSystem>()).ok()?;
    let mut fallback_esp: Option<Handle> = None;
    for &handle in handles.iter() {
        if is_ab_slot_efi_partition(handle) {
            continue;
        }
        if !is_efi_system_partition(handle) {
            continue;
        }
        if volume_has_path(handle, UEFI_CONFIG_PATH) || volume_has_path(handle, UEFI_DECKBOOT_DIR) {
            return Some(handle);
        }
        if fallback_esp.is_none() {
            fallback_esp = Some(handle);
        }
    }
    fallback_esp
}

fn is_efi_system_partition(handle: Handle) -> bool {
    let Ok(pinfo) = open_protocol_get::<PartitionInfo>(handle) else {
        return false;
    };
    if pinfo.is_system() {
        return true;
    }
    if let Some(gpt) = pinfo.gpt_partition_entry() {
        let part_type = gpt.partition_type_guid;
        return part_type == GptPartitionType::EFI_SYSTEM_PARTITION;
    }
    false
}

fn is_ab_slot_efi_partition(handle: Handle) -> bool {
    let Ok(pinfo) = open_protocol_get::<PartitionInfo>(handle) else {
        return false;
    };
    let Some(gpt) = pinfo.gpt_partition_entry() else {
        return false;
    };
    let raw_name: [u16; 36] = gpt.partition_name;
    let end = raw_name
        .iter()
        .position(|&u| u == 0)
        .unwrap_or(raw_name.len());
    let name: String = char::decode_utf16(raw_name[..end].iter().copied())
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case("efi-a") || trimmed.eq_ignore_ascii_case("efi-b")
}

fn volume_has_path(handle: Handle, path: &str) -> bool {
    let Ok(path16) = CString16::try_from(path) else {
        return false;
    };
    let Ok(mut sfs) = open_protocol_get::<SimpleFileSystem>(handle) else {
        return false;
    };
    let Ok(mut root) = sfs.open_volume() else {
        return false;
    };
    root.open(&path16, FileMode::Read, FileAttribute::empty())
        .is_ok()
}

fn to_cstr16(path: &str) -> Result<CString16, StateBackendError> {
    CString16::try_from(path)
        .map_err(|_| StateBackendError::Io(format!("invalid UCS-2 path: {path}")))
}

fn map_uefi_state_err(op: &str, status: Status) -> StateBackendError {
    if status == Status::WRITE_PROTECTED || status == Status::ACCESS_DENIED {
        return StateBackendError::ReadOnly;
    }
    StateBackendError::Io(format!("{op} failed: {status:?}"))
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
    // single-threaded and every returned `ScopedProtocol<P>` is short-lived and dropped
    // before returning so no aliased `&mut P` coexists and no handles leak before chainload.
    unsafe { boot::open_protocol::<P>(params, OpenProtocolAttributes::GetProtocol) }
}
