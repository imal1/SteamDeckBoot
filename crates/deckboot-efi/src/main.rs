#![cfg_attr(target_os = "uefi", no_main)]
#![cfg_attr(target_os = "uefi", no_std)]

#[cfg(target_os = "uefi")]
mod uefi_app {
    extern crate alloc;

    #[cfg(not(feature = "smoke-chainload"))]
    use core::time::Duration;

    use boot_config::{HOST_ESP_EFI_PATH, VERSION, component_banner};
    #[cfg(not(feature = "smoke-chainload"))]
    use deckboot_efi::discovery::{ScanMode, format_discovery_report_lines};
    #[cfg(not(feature = "smoke-chainload"))]
    use deckboot_efi::uefi_discovery::discover_uefi_targets;
    use uefi::prelude::*;

    #[entry]
    fn main() -> Status {
        let _ = uefi::helpers::init();

        let banner = component_banner("boot-manager", VERSION);
        uefi::println!("{banner}");
        uefi::println!("Host ESP path: {HOST_ESP_EFI_PATH}");

        #[cfg(feature = "smoke-chainload")]
        deckboot_efi::uefi_boot_exec::run_smoke_chainload(VERSION);

        #[cfg(not(feature = "smoke-chainload"))]
        {
            let _ = deckboot_efi::uefi_boot_exec::init_uefi_boot_session(VERSION);
            let fast_report = discover_uefi_targets(ScanMode::Fast);
            #[cfg(feature = "smoke-discovery")]
            uefi::println!("[SMOKE_FAST_BEGIN]");
            for line in format_discovery_report_lines(&fast_report) {
                uefi::println!("{line}");
            }
            #[cfg(feature = "smoke-discovery")]
            {
                uefi::println!("[SMOKE_FAST_END]");
                let deep_report = discover_uefi_targets(ScanMode::Deep);
                uefi::println!("[SMOKE_DEEP_BEGIN]");
                for line in format_discovery_report_lines(&deep_report) {
                    uefi::println!("{line}");
                }
                uefi::println!("[SMOKE_DEEP_END]");
            }

            #[cfg(feature = "smoke-shutdown")]
            {
                uefi::println!("Smoke-test mode: requesting clean UEFI shutdown.");
                uefi::runtime::reset(uefi::runtime::ResetType::SHUTDOWN, Status::SUCCESS, None);
                loop {
                    uefi::boot::stall(Duration::from_millis(100));
                }
            }

            #[cfg(not(feature = "smoke-shutdown"))]
            {
                let _ = Duration::from_millis(0);
                Status::SUCCESS
            }
        }
    }
}

#[cfg(not(target_os = "uefi"))]
fn main() {
    eprintln!("deckboot must be built for x86_64-unknown-uefi and executed in UEFI firmware.");
}
