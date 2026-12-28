//! Pure `no_std` Boot Execution orchestrator: Chainload Primary Path, BootNext Fallback with
//! Exclusive Ephemeral Boot Slot, Volatile Boot Handoff Metadata, and Reboot-to-BIOS (`#6`).

mod backend;
mod engine;
mod preference;

pub use backend::{BackendError, BackendErrorKind, BootExecBackend, ResetKind};
pub use engine::{
    BootExecContext, BootExecutionError, BootExecutionOutcome, BootNextError, BootNextOutcome,
    BootNextSlotKind, ChainloadError, ChainloadOutcome, ChainloadStage, EphemeralCleanupReport,
    FirmwareUiError, HandoffWriteReport, cleanup_ephemeral_boot_slots, execute_bootnext,
    execute_chainload, execute_target_with_preference, fallback_to_bootnext_and_remember,
    prepare_bootnext, reboot_to_firmware_ui, supports_reboot_to_firmware_ui,
    write_volatile_handoff,
};
pub use preference::{BootMethod, BootMethodPreferenceStore, MemoryBootMethodPreferences};
