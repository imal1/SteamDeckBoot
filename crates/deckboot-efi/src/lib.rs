#![no_std]

extern crate alloc;

pub mod discovery;

#[cfg(target_os = "uefi")]
pub mod uefi_discovery;
