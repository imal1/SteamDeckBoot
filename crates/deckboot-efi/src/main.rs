#![cfg_attr(target_os = "uefi", no_main)]
#![cfg_attr(target_os = "uefi", no_std)]

#[cfg(target_os = "uefi")]
mod uefi_app {
    extern crate alloc;

    #[cfg(all(
        not(feature = "smoke-chainload"),
        any(feature = "smoke-shutdown", feature = "smoke-menu")
    ))]
    use core::time::Duration;

    use boot_config::{HOST_ESP_EFI_PATH, VERSION, component_banner};
    #[cfg(all(
        not(feature = "smoke-chainload"),
        not(feature = "smoke-menu"),
        feature = "smoke-shutdown"
    ))]
    use deckboot_efi::discovery::{ScanMode, format_discovery_report_lines};
    #[cfg(all(
        not(feature = "smoke-chainload"),
        not(feature = "smoke-menu"),
        feature = "smoke-shutdown"
    ))]
    use deckboot_efi::uefi_discovery::discover_uefi_targets;
    #[cfg(all(
        not(feature = "smoke-chainload"),
        any(feature = "smoke-menu", not(feature = "smoke-shutdown"))
    ))]
    use deckboot_efi::uefi_menu::{UefiMenuOptions, run_menu_session};
    use uefi::prelude::*;
    #[cfg(all(
        not(feature = "smoke-chainload"),
        not(feature = "smoke-menu"),
        not(feature = "smoke-shutdown")
    ))]
    use {
        alloc::format,
        boot_render::{BannerLevel, MenuBanner},
        deckboot_efi::boot_exec::{execute_bootnext, execute_chainload, reboot_to_firmware_ui},
        deckboot_efi::uefi_menu::MenuSessionOutcome,
    };

    #[entry]
    fn main() -> Status {
        let _ = uefi::helpers::init();

        let banner = component_banner("boot-manager", VERSION);
        uefi::println!("{banner}");
        uefi::println!("Host ESP path: {HOST_ESP_EFI_PATH}");

        #[cfg(feature = "smoke-chainload")]
        deckboot_efi::uefi_boot_exec::run_smoke_chainload(VERSION);

        #[cfg(all(not(feature = "smoke-chainload"), feature = "smoke-menu"))]
        {
            let _outcome = run_menu_session(UefiMenuOptions {
                emit_smoke_trace: true,
                ..UefiMenuOptions::default()
            });
            uefi::runtime::reset(uefi::runtime::ResetType::SHUTDOWN, Status::SUCCESS, None);
            loop {
                uefi::boot::stall(Duration::from_millis(100));
            }
        }

        #[cfg(all(
            not(feature = "smoke-chainload"),
            not(feature = "smoke-menu"),
            feature = "smoke-shutdown"
        ))]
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

            uefi::println!("Smoke-test mode: requesting clean UEFI shutdown.");
            uefi::runtime::reset(uefi::runtime::ResetType::SHUTDOWN, Status::SUCCESS, None);
            loop {
                uefi::boot::stall(Duration::from_millis(100));
            }
        }

        #[cfg(all(
            not(feature = "smoke-chainload"),
            not(feature = "smoke-menu"),
            not(feature = "smoke-shutdown")
        ))]
        {
            let (mut exec_backend, exec_ctx, _cleanup) =
                deckboot_efi::uefi_boot_exec::init_uefi_boot_session(VERSION);
            let mut next_banner: Option<MenuBanner> = None;

            loop {
                let outcome = run_menu_session(UefiMenuOptions {
                    initial_banner: next_banner.take(),
                    ..UefiMenuOptions::default()
                });
                match outcome {
                    MenuSessionOutcome::BootTarget {
                        target,
                        use_bootnext,
                        ..
                    } => {
                        if use_bootnext {
                            if let Err(err) =
                                execute_bootnext(&mut exec_backend, &target, &exec_ctx)
                            {
                                next_banner = Some(MenuBanner {
                                    level: BannerLevel::Error,
                                    text: err.message,
                                });
                            }
                        } else if let Err(err) =
                            execute_chainload(&mut exec_backend, &target, &exec_ctx)
                        {
                            let hint = if err.can_fallback_to_bootnext {
                                format!("{} - press [B] for BootNext", err.message)
                            } else {
                                err.message
                            };
                            next_banner = Some(MenuBanner {
                                level: BannerLevel::Error,
                                text: hint,
                            });
                        }
                    }
                    MenuSessionOutcome::EnterBios => {
                        if let Err(err) = reboot_to_firmware_ui(&mut exec_backend) {
                            next_banner = Some(MenuBanner {
                                level: BannerLevel::Error,
                                text: format!("BIOS Firmware Setup unavailable: {err:?}"),
                            });
                        }
                    }
                    MenuSessionOutcome::Exit => {
                        return Status::SUCCESS;
                    }
                }
            }
        }
    }
}

#[cfg(not(target_os = "uefi"))]
fn main() {
    eprintln!("deckboot must be built for x86_64-unknown-uefi and executed in UEFI firmware.");
}
