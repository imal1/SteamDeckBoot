#![no_std]

extern crate alloc;

pub mod discovery;
pub mod menu;

#[cfg(target_os = "uefi")]
pub mod uefi_discovery;
#[cfg(target_os = "uefi")]
pub mod uefi_menu;
