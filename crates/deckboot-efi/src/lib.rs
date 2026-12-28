#![no_std]

extern crate alloc;

pub mod boot_exec;
pub mod discovery;
pub mod loop_guard;
pub mod menu;

#[cfg(target_os = "uefi")]
pub mod uefi_boot_exec;
#[cfg(target_os = "uefi")]
pub mod uefi_discovery;
#[cfg(target_os = "uefi")]
pub mod uefi_menu;
#[cfg(target_os = "uefi")]
pub mod uefi_state;
