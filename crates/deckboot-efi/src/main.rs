#![no_main]
#![no_std]

extern crate alloc;

use boot_config::{HOST_ESP_EFI_PATH, VERSION, component_banner};
use uefi::prelude::*;

#[entry]
fn main() -> Status {
    let _ = uefi::helpers::init();

    let banner = component_banner("boot-manager", VERSION);
    uefi::println!("{banner}");
    uefi::println!("Host ESP path: {HOST_ESP_EFI_PATH}");

    #[cfg(feature = "smoke-shutdown")]
    {
        uefi::println!("Smoke-test mode: requesting clean UEFI shutdown.");
        uefi::runtime::reset(uefi::runtime::ResetType::SHUTDOWN, Status::SUCCESS, None);
    }

    Status::SUCCESS
}
