#![no_std]

extern crate alloc;

pub mod boot_exec;
pub mod discovery;

#[cfg(target_os = "uefi")]
pub mod uefi_boot_exec;
#[cfg(target_os = "uefi")]
pub mod uefi_discovery;
