#![cfg_attr(target_os = "uefi", no_main)]
#![cfg_attr(target_os = "uefi", no_std)]

#[cfg(target_os = "uefi")]
mod uefi_app {
    extern crate alloc;

    #[cfg(all(
        not(feature = "smoke-chainload"),
        any(
            feature = "smoke-shutdown",
            feature = "smoke-menu",
            feature = "smoke-loop-guard"
        )
    ))]
    use core::time::Duration;

    use boot_config::{HOST_ESP_EFI_PATH, VERSION, component_banner};
    #[cfg(all(
        not(feature = "smoke-chainload"),
        not(feature = "smoke-menu"),
        not(feature = "smoke-loop-guard"),
        feature = "smoke-shutdown"
    ))]
    use deckboot_efi::discovery::{ScanMode, format_discovery_report_lines};
    #[cfg(all(
        not(feature = "smoke-chainload"),
        not(feature = "smoke-menu"),
        not(feature = "smoke-loop-guard"),
        feature = "smoke-shutdown"
    ))]
    use deckboot_efi::uefi_discovery::discover_uefi_targets;
    #[cfg(all(
        not(feature = "smoke-chainload"),
        any(
            feature = "smoke-menu",
            feature = "smoke-loop-guard",
            not(feature = "smoke-shutdown")
        )
    ))]
    use deckboot_efi::uefi_menu::{UefiMenuOptions, run_menu_session};
    use uefi::prelude::*;
    #[cfg(all(
        not(feature = "smoke-chainload"),
        not(feature = "smoke-menu"),
        any(feature = "smoke-loop-guard", not(feature = "smoke-shutdown"))
    ))]
    use {
        alloc::format,
        boot_render::{BannerLevel, MenuBanner},
        deckboot_efi::boot_exec::{
            BackendError, BackendErrorKind, execute_bootnext, execute_chainload,
            reboot_to_firmware_ui,
        },
        deckboot_efi::loop_guard::record_sync_boot_failure_best_effort,
        deckboot_efi::uefi_menu::MenuSessionOutcome,
        deckboot_efi::uefi_state::UefiStateFileBackend,
    };

    #[cfg(all(
        not(feature = "smoke-chainload"),
        not(feature = "smoke-menu"),
        any(feature = "smoke-loop-guard", not(feature = "smoke-shutdown"))
    ))]
    fn backend_error_status_low32(err: Option<&BackendError>) -> u32 {
        match err.map(|e| e.kind) {
            Some(BackendErrorKind::FirmwareStatus(code)) => {
                let low = (code & 0xFFFF_FFFF) as u32;
                if low == 0 { 1 } else { low }
            }
            Some(BackendErrorKind::LoadError) => 1,
            Some(BackendErrorKind::NotFound) => 14,
            Some(BackendErrorKind::AccessDenied) => 15,
            Some(BackendErrorKind::SecurityViolation) => 26,
            Some(_) => 0xFFFF_FFFF,
            None => 1,
        }
    }

    #[entry]
    fn main() -> Status {
        let _ = uefi::helpers::init();

        let banner = component_banner("boot-manager", VERSION);
        uefi::println!("{banner}");
        uefi::println!("Host ESP path: {HOST_ESP_EFI_PATH}");

        #[cfg(feature = "smoke-chainload")]
        deckboot_efi::uefi_boot_exec::run_smoke_chainload(VERSION);

        #[cfg(all(
            not(feature = "smoke-chainload"),
            not(feature = "smoke-loop-guard"),
            feature = "smoke-menu"
        ))]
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
            not(feature = "smoke-loop-guard"),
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
            any(feature = "smoke-loop-guard", not(feature = "smoke-shutdown"))
        ))]
        {
            let (mut exec_backend, exec_ctx, mut cleanup) =
                deckboot_efi::uefi_boot_exec::init_uefi_boot_session(VERSION);
            let mut state_backend = UefiStateFileBackend::new();
            let mut next_banner: Option<MenuBanner> = None;
            let mut retry_target_id = None;

            loop {
                if !cleanup.warnings.is_empty() && next_banner.is_none() {
                    next_banner = Some(MenuBanner {
                        level: BannerLevel::Warning,
                        text: format!("BootNext cleanup: {}", cleanup.warnings[0]),
                    });
                }
                let outcome = run_menu_session(UefiMenuOptions {
                    initial_banner: next_banner.take(),
                    retry_target_id: retry_target_id.take(),
                    emit_smoke_trace: cfg!(feature = "smoke-loop-guard"),
                    emit_loop_guard_trace: cfg!(feature = "smoke-loop-guard"),
                    ..UefiMenuOptions::default()
                });
                match outcome {
                    MenuSessionOutcome::BootTarget {
                        target,
                        use_bootnext,
                        armed_state,
                        ..
                    } => {
                        retry_target_id = Some(target.id.clone());
                        if use_bootnext {
                            if let Err(err) =
                                execute_bootnext(&mut exec_backend, &target, &exec_ctx)
                            {
                                let code = backend_error_status_low32(err.backend_error.as_ref());
                                let _ = record_sync_boot_failure_best_effort(
                                    &mut state_backend,
                                    &target,
                                    code,
                                    armed_state.as_deref(),
                                );
                                next_banner = Some(MenuBanner {
                                    level: BannerLevel::Error,
                                    text: err.message,
                                });
                            }
                        } else {
                            match execute_chainload(&mut exec_backend, &target, &exec_ctx) {
                                Ok(_) => {
                                    #[cfg(feature = "smoke-loop-guard")]
                                    {
                                        uefi::runtime::reset(
                                            uefi::runtime::ResetType::SHUTDOWN,
                                            Status::SUCCESS,
                                            None,
                                        );
                                        loop {
                                            uefi::boot::stall(Duration::from_millis(100));
                                        }
                                    }
                                }
                                Err(err) => {
                                    let code = backend_error_status_low32(Some(&err.backend_error));
                                    let _ = record_sync_boot_failure_best_effort(
                                        &mut state_backend,
                                        &target,
                                        code,
                                        armed_state.as_deref(),
                                    );
                                    #[cfg(feature = "smoke-loop-guard")]
                                    uefi::println!(
                                        "[LOOP_GUARD_SYNC_ERR] target={} msg=\"{}\"",
                                        target.id,
                                        err.message
                                    );
                                    let hint = if err.can_fallback_to_bootnext {
                                        format!(
                                            "{:?} failed - [B] BootNext, [Enter] retry",
                                            err.stage
                                        )
                                    } else {
                                        err.message
                                    };
                                    next_banner = Some(MenuBanner {
                                        level: BannerLevel::Error,
                                        text: hint,
                                    });
                                }
                            }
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
                cleanup = deckboot_efi::boot_exec::cleanup_ephemeral_boot_slots(&mut exec_backend);
            }
        }
    }
}

#[cfg(not(target_os = "uefi"))]
fn main() {
    eprintln!("deckboot must be built for x86_64-unknown-uefi and executed in UEFI firmware.");
}
