//! Firmware execution backend seam separating pure `no_std` Chainload, BootNext,
//! Ephemeral Boot Slot, Volatile Handoff, and Reboot-to-BIOS policy from UEFI services.

use alloc::string::String;
use alloc::vec::Vec;

/// Categorized UEFI firmware / backend execution error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendErrorKind {
    NotFound,
    Unsupported,
    InvalidParameter,
    AccessDenied,
    LoadError,
    SecurityViolation,
    OutOfResources,
    DeviceError,
    FirmwareStatus(usize),
}

/// Structured diagnostic error returned by [`BootExecBackend`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackendError {
    pub kind: BackendErrorKind,
    pub message: String,
}

impl BackendError {
    #[must_use]
    pub fn new(kind: BackendErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// Requested UEFI runtime system reset transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResetKind {
    Warm,
    Cold,
    Shutdown,
}

/// Testable firmware seam for `deckboot-efi` boot execution (`#6`).
pub trait BootExecBackend {
    type ImageHandle: Copy + Eq + core::fmt::Debug;

    /// Returns monotonic elapsed microseconds for volatile Boot Handoff timestamps.
    fn current_time_usec(&mut self) -> u64;

    /// Returns Host ESP lowercase hyphenated GPT partition UUID if available.
    fn loader_device_part_uuid(&self) -> Option<String>;

    /// Disables UEFI's 5-minute boot watchdog (`SetWatchdogTimer(0, ...)`).
    fn disable_watchdog(&mut self) -> Result<(), BackendError>;

    /// Appends `uefi_file_path` onto packed `partition_device_path` bytes, returning a complete
    /// `EFI_DEVICE_PATH_PROTOCOL` terminated by `END_ENTIRE`.
    fn build_target_device_path(
        &mut self,
        partition_device_path: &[u8],
        uefi_file_path: &str,
    ) -> Result<Vec<u8>, BackendError>;

    /// Reads a raw UEFI variable returning `Ok(Some((data, attributes)))`, or `Ok(None)` if absent.
    fn get_variable(
        &mut self,
        vendor_guid: [u8; 16],
        name: &str,
    ) -> Result<Option<(Vec<u8>, u32)>, BackendError>;

    /// Writes a raw UEFI variable with explicit UEFI attribute bitmask.
    fn set_variable(
        &mut self,
        vendor_guid: [u8; 16],
        name: &str,
        attributes: u32,
        data: &[u8],
    ) -> Result<(), BackendError>;

    /// Deletes a UEFI variable (idempotent when already absent).
    fn delete_variable(&mut self, vendor_guid: [u8; 16], name: &str) -> Result<(), BackendError>;

    /// Lists all variable names currently present under `vendor_guid`.
    fn list_variable_names(&mut self, vendor_guid: [u8; 16]) -> Result<Vec<String>, BackendError>;

    /// Loads an EFI image from a complete packed `EFI_DEVICE_PATH_PROTOCOL`.
    fn load_image_from_device_path(
        &mut self,
        device_path: &[u8],
    ) -> Result<Self::ImageHandle, BackendError>;

    /// Transfers control to a previously loaded EFI image.
    fn start_image(&mut self, handle: Self::ImageHandle) -> Result<(), BackendError>;

    /// Unloads a previously loaded EFI image cleanly on failure or clean return.
    fn unload_image(&mut self, handle: Self::ImageHandle) -> Result<(), BackendError>;

    /// Triggers a UEFI runtime reset.
    fn reset_system(&mut self, kind: ResetKind) -> Result<(), BackendError>;
}
