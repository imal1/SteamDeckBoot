#![no_std]

extern crate alloc;

pub mod boot_option;
pub mod config;
pub mod handoff;
pub mod pe;
pub mod state;

use alloc::format;
use alloc::string::String;

pub use config::{
    BootConfig, CONFIG_SCHEMA_VERSION, ConfigError, HOST_ESP_CONFIG_PATH, LoadedConfig,
    MAX_CONFIG_BYTES, RotationSetting, ThemeColor, ThemeConfig, UEFI_CONFIG_PATH,
};
pub use state::{
    BootLoopState, BootLoopStateStatus, FLAG_AUTO_COUNTDOWN, FLAG_BOOTNEXT_PATH,
    FLAG_GUARDED_TARGET, FLAG_SYNC_START_FAILED, HOST_ESP_STATE_PATH, STATE_BIN_SIZE, STATE_MAGIC,
    STATE_VERSION, StateBinError, TARGET_ID_PREVIEW_MAX_BYTES, UEFI_STATE_PATH, crc32_ieee,
    hash_target_id,
};

/// Canonical product identifier locked by ADR-0008.
pub const PRODUCT_NAME: &str = "DeckBoot";

/// Workspace crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Canonical UEFI NVRAM Firmware Boot Entry label (ADR-0008).
pub const NVRAM_BOOT_LABEL: &str = "DeckBoot";

/// Canonical Host ESP directory for DeckBoot assets and configuration (ADR-0008).
pub const HOST_ESP_DIR: &str = "/esp/EFI/deckboot";

/// A rollback is not committed until this marker has been durably removed.
pub const ROLLBACK_MARKER: &str = "rollback.pending";

/// Canonical Host ESP path for the Boot Manager UEFI binary (ADR-0008).
pub const HOST_ESP_EFI_PATH: &str = "/esp/EFI/deckboot/deckboot.efi";

/// Canonical SteamOS persistent directory for the Privileged Helper binary (ADR-0008).
pub const STEAMOS_HELPER_DIR: &str = "/opt/deckboot/";

/// Formats the canonical DeckBoot version banner (`DeckBoot v<version>`).
#[must_use]
pub fn version_banner(version: &str) -> String {
    format!("{PRODUCT_NAME} v{version}")
}

/// Formats a component-scoped DeckBoot version banner (`DeckBoot v<version> [<component>]`).
#[must_use]
pub fn component_banner(component: &str, version: &str) -> String {
    format!("{PRODUCT_NAME} v{version} [{component}]")
}
