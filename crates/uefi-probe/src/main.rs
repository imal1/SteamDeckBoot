#![no_main]
#![no_std]

extern crate alloc;

use boot_config::{VERSION, component_banner};
use uefi::prelude::*;

#[entry]
fn main() -> Status {
    let _ = uefi::helpers::init();

    let banner = component_banner("uefi-probe", VERSION);
    uefi::println!("{banner}");
    uefi::println!("Read-only hardware probe placeholder (zero NVRAM/ESP writes).");

    #[cfg(feature = "smoke-shutdown")]
    {
        uefi::println!("Smoke-test mode: requesting clean UEFI shutdown.");
        uefi::runtime::reset(uefi::runtime::ResetType::SHUTDOWN, Status::SUCCESS, None);
    }

    Status::SUCCESS
}
