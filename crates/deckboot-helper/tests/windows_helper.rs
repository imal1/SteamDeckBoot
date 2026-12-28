use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use boot_config::boot_option::{
    EFI_GLOBAL_VARIABLE_GUID_STR, EFI_VARIABLE_NV_BS_RT, EFI_VARIABLE_VOLATILE_BS_RT,
    EfiLoadOption, append_file_path_node_bytes, decode_boot_order, encode_boot_order,
    format_boot_var_name,
};
use boot_config::handoff::{BootHandoffPayload, HandoffSource, build_handoff_variables};
use deckboot_helper::windows_logic::{
    BootGuardTaskSpec, BootGuardTaskTrigger, ElevationStatus, FirmwareReadAction,
    INITIAL_FIRMWARE_VAR_BUF_BYTES, MAX_FIRMWARE_VAR_BUF_BYTES, RawWindowsVolumeInfo,
    TaskLifecycleOp, TaskState, WIN32_DRIVE_FIXED, WIN32_DRIVE_REMOVABLE,
    WIN32_ERROR_ACCESS_DENIED, WIN32_ERROR_ENVVAR_NOT_FOUND, WIN32_ERROR_INSUFFICIENT_BUFFER,
    WIN32_ERROR_INVALID_FUNCTION, WIN32_ERROR_NOT_ALL_ASSIGNED, WIN32_ERROR_PRIVILEGE_NOT_HELD,
    WindowsCliAction, WindowsCliCommand, build_boot_guard_task_spec, build_boot_var_probe_plan,
    build_uac_elevation_plan, bytes_to_lba, classify_firmware_read_error,
    classify_firmware_write_error, classify_privilege_adjust_error, classify_token_elevation,
    convert_windows_volume, format_win32_efi_guid, normalize_volume_guid_path,
    parse_secure_boot_and_setup_mode, parse_windows_cli_args, plan_task_install, plan_task_toggle,
    plan_task_uninstall, quote_win32_arg, resolve_program_data_paths,
    select_windows_esp_candidates, to_wide_nul, validate_boot_guard_task_spec,
    volume_device_open_path,
};
use deckboot_helper::{
    BootGuardReport, DECKBOOT_EFI_FILENAME, DECKBOOT_EFI_UEFI_PATH, DeployedServiceInfo,
    EfiVarRecord, FirmwareBackend, FsEspBackend, GPT_ESP_TYPE_GUID, HelperCore, HelperError,
    HelperPlatform, HostEspCandidate, HostProbe, InstallRequest, RemovedServiceInfo,
    SecureBootState, ServiceBackend, UninstallRequest, WINDOWS_HELPER_EXE_NAME,
    WINDOWS_TASK_FOLDER, WINDOWS_TASK_FULL_PATH, WINDOWS_TASK_NAME, WINDOWS_TASK_SYSTEM_ACCOUNT,
    build_gpt_hd_device_path, sha256_hex,
};
use tempfile::TempDir;

#[test]
fn win32_efi_guid_formatting_validates_and_adds_canonical_braces() {
    assert_eq!(
        format_win32_efi_guid("8be4df61-93ca-11d2-aa0d-00e098032b8c").unwrap(),
        "{8be4df61-93ca-11d2-aa0d-00e098032b8c}"
    );
    assert_eq!(
        format_win32_efi_guid("{8BE4DF61-93CA-11D2-AA0D-00E098032B8C}").unwrap(),
        "{8be4df61-93ca-11d2-aa0d-00e098032b8c}"
    );
    assert!(matches!(
        format_win32_efi_guid("not-a-guid"),
        Err(HelperError::FirmwareIo { .. })
    ));
    assert!(matches!(
        format_win32_efi_guid("8be4df61-93ca-11d2-aa0d-00e098032b8\0"),
        Err(HelperError::FirmwareIo { .. })
    ));
}

#[test]
fn wide_nul_encoding_encodes_utf16_and_rejects_interior_nul() {
    let encoded = to_wide_nul("BootOrder").unwrap();
    assert_eq!(encoded.last(), Some(&0u16));
    assert_eq!(encoded.len(), "BootOrder".len() + 1);
    assert!(matches!(
        to_wide_nul("Boot\0Order"),
        Err(HelperError::FirmwareIo { .. })
    ));
}

#[test]
fn privilege_adjust_check_detects_error_not_all_assigned_and_permission_errors() {
    assert!(classify_privilege_adjust_error(0).is_ok());
    assert!(matches!(
        classify_privilege_adjust_error(WIN32_ERROR_NOT_ALL_ASSIGNED),
        Err(HelperError::PermissionDenied { .. })
    ));
    assert!(matches!(
        classify_privilege_adjust_error(WIN32_ERROR_PRIVILEGE_NOT_HELD),
        Err(HelperError::PermissionDenied { .. })
    ));
    assert!(matches!(
        classify_privilege_adjust_error(WIN32_ERROR_ACCESS_DENIED),
        Err(HelperError::PermissionDenied { .. })
    ));
}

#[test]
fn firmware_read_and_write_error_classification_handles_buffer_growth_not_found_and_permissions() {
    assert_eq!(
        classify_firmware_read_error(
            WIN32_ERROR_ENVVAR_NOT_FOUND,
            256,
            MAX_FIRMWARE_VAR_BUF_BYTES
        ),
        FirmwareReadAction::NotFound
    );
    assert_eq!(
        classify_firmware_read_error(
            WIN32_ERROR_INSUFFICIENT_BUFFER,
            512,
            MAX_FIRMWARE_VAR_BUF_BYTES
        ),
        FirmwareReadAction::RetryWithSize(1024)
    );
    // Caps cleanly and rejects exceeding max buffer size
    assert!(matches!(
        classify_firmware_read_error(
            WIN32_ERROR_INSUFFICIENT_BUFFER,
            MAX_FIRMWARE_VAR_BUF_BYTES,
            MAX_FIRMWARE_VAR_BUF_BYTES
        ),
        FirmwareReadAction::IoError(_)
    ));
    assert!(matches!(
        classify_firmware_read_error(
            WIN32_ERROR_PRIVILEGE_NOT_HELD,
            512,
            MAX_FIRMWARE_VAR_BUF_BYTES
        ),
        FirmwareReadAction::PermissionDenied(_)
    ));
    assert!(matches!(
        classify_firmware_read_error(
            WIN32_ERROR_INVALID_FUNCTION,
            512,
            MAX_FIRMWARE_VAR_BUF_BYTES
        ),
        FirmwareReadAction::UnsupportedFirmware(_)
    ));

    assert!(matches!(
        classify_firmware_write_error(WIN32_ERROR_PRIVILEGE_NOT_HELD, "BootOrder"),
        HelperError::PermissionDenied { .. }
    ));
    assert!(matches!(
        classify_firmware_write_error(WIN32_ERROR_ACCESS_DENIED, "BootOrder"),
        HelperError::PermissionDenied { .. }
    ));
    assert!(matches!(
        classify_firmware_write_error(WIN32_ERROR_INVALID_FUNCTION, "BootOrder"),
        HelperError::FirmwareIo { .. }
    ));
}

#[test]
fn boot_var_probe_plan_includes_boot_order_current_next_standard_ephemeral_and_insyde_slots() {
    let plan = build_boot_var_probe_plan(&[0x3456, 0x0001, 0x2001], Some(0x0002), Some(0x0080));
    // Must be sorted and deduplicated
    assert!(plan.windows(2).all(|w| w[0] < w[1]));
    // Explicit BootOrder / BootCurrent / BootNext slots included even outside standard ranges
    assert!(plan.contains(&0x3456));
    assert!(plan.contains(&0x0001));
    assert!(plan.contains(&0x0002));
    assert!(plan.contains(&0x0080));
    // Standard OS + Ephemeral range + Insyde generic range covered
    assert!(plan.contains(&0x0000));
    assert!(plan.contains(&0x00FF));
    assert!(plan.contains(&0x01FF));
    assert!(plan.contains(&0x2001));
    assert!(plan.contains(&0x2003));
}

#[test]
fn secure_boot_and_setup_mode_parsing_matches_uefi_spec() {
    assert_eq!(
        parse_secure_boot_and_setup_mode(Some(&[0]), Some(&[1])),
        (SecureBootState::Disabled, Some(true))
    );
    assert_eq!(
        parse_secure_boot_and_setup_mode(Some(&[1]), Some(&[0])),
        (SecureBootState::Enabled, Some(false))
    );
    assert_eq!(
        parse_secure_boot_and_setup_mode(None, None),
        (SecureBootState::Unknown, None)
    );
    assert_eq!(
        parse_secure_boot_and_setup_mode(Some(&[2]), Some(&[])),
        (SecureBootState::Unknown, None)
    );
}

#[test]
fn volume_guid_path_normalization_and_device_open_path_strip_trailing_backslash() {
    let norm =
        normalize_volume_guid_path(r"\\?\Volume{E612F95E-1111-4222-8333-444455556666}\").unwrap();
    assert_eq!(norm, r"\\?\Volume{e612f95e-1111-4222-8333-444455556666}\");

    // Accepts without trailing backslash and normalizes to trailing backslash for FS access
    let norm2 =
        normalize_volume_guid_path(r"\\?\Volume{e612f95e-1111-4222-8333-444455556666}").unwrap();
    assert_eq!(norm2, r"\\?\Volume{e612f95e-1111-4222-8333-444455556666}\");

    // Device open path MUST strip the trailing backslash for CreateFileW + IOCTL
    assert_eq!(
        volume_device_open_path(&norm).unwrap(),
        r"\\?\Volume{e612f95e-1111-4222-8333-444455556666}"
    );

    // Rejects drive letters, traversal, or malformed GUIDs
    assert!(normalize_volume_guid_path(r"C:\").is_err());
    assert!(normalize_volume_guid_path(r"\\?\Volume{not-a-guid}\").is_err());
    assert!(
        normalize_volume_guid_path(r"\\?\Volume{e612f95e-1111-4222-8333-444455556666}\..\")
            .is_err()
    );
}

#[test]
fn windows_esp_volume_selection_accepts_gpt_esp_and_strictly_rejects_steamos_ab_and_removable() {
    let valid_esp = RawWindowsVolumeInfo {
        volume_guid_path: r"\\?\Volume{e612f95e-1111-4222-8333-444455556666}\".to_string(),
        is_gpt: true,
        partition_type_guid: Some(GPT_ESP_TYPE_GUID.to_string()),
        partition_guid: Some("e612f95e-1111-4222-8333-444455556666".to_string()),
        partition_name: Some("esp".to_string()),
        partition_number: 1,
        starting_offset_bytes: 2048 * 512,
        partition_length_bytes: 524_288 * 512,
        bytes_per_sector: 512,
        free_bytes: 120 * 1024 * 1024,
        total_bytes: 256 * 1024 * 1024,
        read_only: false,
        drive_type: Some(WIN32_DRIVE_FIXED),
    };

    for drive_type in [None, Some(0)] {
        assert!(
            convert_windows_volume(&RawWindowsVolumeInfo {
                drive_type,
                ..valid_esp.clone()
            })
            .is_err()
        );
    }
    for bytes_per_sector in [0, 1, 256] {
        assert!(
            convert_windows_volume(&RawWindowsVolumeInfo {
                bytes_per_sector,
                ..valid_esp.clone()
            })
            .is_err()
        );
    }

    // SteamOS efi-A: Basic Data GUID on real Steam Deck
    let steamos_efi_a_basic = RawWindowsVolumeInfo {
        volume_guid_path: r"\\?\Volume{05020993-4754-4ec2-bc88-8d8a4379849e}\".to_string(),
        partition_type_guid: Some("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7".to_string()),
        partition_guid: Some("05020993-4754-4ec2-bc88-8d8a4379849e".to_string()),
        partition_name: Some("efi-A".to_string()),
        partition_number: 2,
        ..valid_esp.clone()
    };

    // SteamOS efi-B even if someone forged GPT_ESP_TYPE_GUID on it!
    let steamos_efi_b_forged = RawWindowsVolumeInfo {
        volume_guid_path: r"\\?\Volume{05020993-4754-4ec2-bc88-8d8a4379849f}\".to_string(),
        partition_type_guid: Some(GPT_ESP_TYPE_GUID.to_string()),
        partition_guid: Some("05020993-4754-4ec2-bc88-8d8a4379849f".to_string()),
        partition_name: Some("efi-B".to_string()),
        partition_number: 3,
        ..valid_esp.clone()
    };

    // Removable USB/SD card with an ESP partition must be excluded from internal Host ESP selection
    let removable_usb_esp = RawWindowsVolumeInfo {
        volume_guid_path: r"\\?\Volume{aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee}\".to_string(),
        partition_guid: Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".to_string()),
        partition_name: Some("USB-ESP".to_string()),
        drive_type: Some(WIN32_DRIVE_REMOVABLE),
        ..valid_esp.clone()
    };

    // MBR (non-GPT) partition
    let mbr_part = RawWindowsVolumeInfo {
        volume_guid_path: r"\\?\Volume{11111111-2222-4333-8444-555555555555}\".to_string(),
        is_gpt: false,
        ..valid_esp.clone()
    };

    assert!(convert_windows_volume(&steamos_efi_a_basic).is_err());
    assert!(convert_windows_volume(&steamos_efi_b_forged).is_err());
    assert!(convert_windows_volume(&removable_usb_esp).is_err());
    assert!(convert_windows_volume(&mbr_part).is_err());

    let selected = select_windows_esp_candidates(&[
        steamos_efi_a_basic,
        steamos_efi_b_forged,
        removable_usb_esp,
        mbr_part,
        valid_esp,
    ]);
    assert_eq!(selected.len(), 1);
    assert_eq!(
        selected[0].mount_path,
        r"\\?\Volume{e612f95e-1111-4222-8333-444455556666}\"
    );
    assert_eq!(selected[0].partition_number, 1);
    assert_eq!(selected[0].partition_start_lba, 2048);
    assert_eq!(selected[0].partition_size_lba, 524_288);
    assert!(selected[0].writable);

    // LBA conversion checks
    assert_eq!(bytes_to_lba(4096 * 100, 4096).unwrap(), 100);
    assert_eq!(bytes_to_lba(512 * 2048, 0).unwrap(), 2048);
    assert!(bytes_to_lba(513, 512).is_err());
}

#[test]
fn program_data_install_paths_enforce_confinement_and_reject_traversal() {
    let paths = resolve_program_data_paths(r"C:\ProgramData").unwrap();
    assert_eq!(paths.base_dir, r"C:\ProgramData\DeckBoot");
    assert_eq!(
        paths.helper_exe,
        r"C:\ProgramData\DeckBoot\deckboot-helper.exe"
    );
    assert_eq!(paths.state_dir, r"C:\ProgramData\DeckBoot\state");
    assert_eq!(paths.snapshots_dir, r"C:\ProgramData\DeckBoot\snapshots");

    // Trailing slash normalized
    let paths2 = resolve_program_data_paths(r"D:\ProgramData\").unwrap();
    assert_eq!(paths2.base_dir, r"D:\ProgramData\DeckBoot");

    // Rejects empty, relative, UNC, or traversal paths
    assert!(resolve_program_data_paths("").is_err());
    assert!(resolve_program_data_paths(r"ProgramData").is_err());
    assert!(resolve_program_data_paths(r"\\attacker\share").is_err());
    assert!(resolve_program_data_paths(r"C:\ProgramData\..\Windows").is_err());
}

#[test]
fn task_scheduler_boot_guard_spec_is_battery_safe_system_highest_and_validated() {
    let spec =
        build_boot_guard_task_spec(r"C:\ProgramData\DeckBoot\deckboot-helper.exe", true, false)
            .unwrap();

    assert_eq!(spec.folder_path, WINDOWS_TASK_FOLDER);
    assert_eq!(spec.task_name, WINDOWS_TASK_NAME);
    assert_eq!(spec.full_path, WINDOWS_TASK_FULL_PATH);
    assert_eq!(spec.principal_user_id, WINDOWS_TASK_SYSTEM_ACCOUNT);
    assert!(spec.run_level_highest);
    assert!(spec.logon_service_account);
    assert!(spec.enabled);
    // CRITICAL for Steam Deck handheld battery operation!
    assert!(!spec.disallow_start_if_on_batteries);
    assert!(!spec.stop_if_going_on_batteries);
    assert!(spec.start_when_available);
    assert_eq!(spec.triggers, vec![BootGuardTaskTrigger::Boot]);
    assert_eq!(
        spec.exec_path,
        r"C:\ProgramData\DeckBoot\deckboot-helper.exe"
    );
    assert_eq!(spec.exec_arguments, "boot-guard");
    validate_boot_guard_task_spec(&spec).unwrap();

    // Optional logon fallback trigger supported
    let spec_logon =
        build_boot_guard_task_spec(r"C:\ProgramData\DeckBoot\deckboot-helper.exe", false, true)
            .unwrap();
    assert!(!spec_logon.enabled);
    assert_eq!(
        spec_logon.triggers,
        vec![
            BootGuardTaskTrigger::Boot,
            BootGuardTaskTrigger::LogonFallback
        ]
    );
    validate_boot_guard_task_spec(&spec_logon).unwrap();

    // Validation rejects battery-hostile or non-SYSTEM or tampered specs
    let mut bad_battery: BootGuardTaskSpec = spec.clone();
    bad_battery.disallow_start_if_on_batteries = true;
    assert!(validate_boot_guard_task_spec(&bad_battery).is_err());

    let mut bad_stop_battery = spec.clone();
    bad_stop_battery.stop_if_going_on_batteries = true;
    assert!(validate_boot_guard_task_spec(&bad_stop_battery).is_err());

    let mut bad_args = spec.clone();
    bad_args.exec_arguments = "install --efi evil.efi".to_string();
    assert!(validate_boot_guard_task_spec(&bad_args).is_err());

    let mut bad_user = spec.clone();
    bad_user.principal_user_id = "Administrator".to_string();
    assert!(validate_boot_guard_task_spec(&bad_user).is_err());
}

#[test]
fn task_scheduler_state_machine_handles_install_toggle_and_uninstall_folder_cleanup() {
    let exe = r"C:\ProgramData\DeckBoot\deckboot-helper.exe";

    // Install enabled -> registers task enabled
    let (ops, state) = plan_task_install(exe, true).unwrap();
    assert_eq!(state, TaskState::Registered { enabled: true });
    assert!(
        matches!(ops.as_slice(), [TaskLifecycleOp::EnsureFolder(_), TaskLifecycleOp::RegisterTask(s)] if s.enabled)
    );

    // Toggle off while registered -> SetEnabled(false)
    let (ops_off, state_off) = plan_task_toggle(state, exe, false).unwrap();
    assert_eq!(state_off, TaskState::Registered { enabled: false });
    assert_eq!(ops_off, vec![TaskLifecycleOp::SetEnabled(false)]);

    // Toggle on while absent -> ensures folder + registers enabled task
    let (ops_on_absent, state_on_absent) = plan_task_toggle(TaskState::Absent, exe, true).unwrap();
    assert_eq!(state_on_absent, TaskState::Registered { enabled: true });
    assert!(
        matches!(ops_on_absent.as_slice(), [TaskLifecycleOp::EnsureFolder(_), TaskLifecycleOp::RegisterTask(s)] if s.enabled)
    );

    // Toggle off while absent -> idempotent no-op
    let (ops_noop, state_noop) = plan_task_toggle(TaskState::Absent, exe, false).unwrap();
    assert_eq!(state_noop, TaskState::Absent);
    assert!(ops_noop.is_empty());

    // Uninstall while registered -> delete task first, then delete \DeckBoot folder
    let (ops_rm, state_rm) = plan_task_uninstall(state_on_absent);
    assert_eq!(state_rm, TaskState::Absent);
    assert_eq!(
        ops_rm,
        vec![
            TaskLifecycleOp::DeleteTask {
                folder_path: WINDOWS_TASK_FOLDER.to_string(),
                task_name: WINDOWS_TASK_NAME.to_string(),
            },
            TaskLifecycleOp::DeleteFolderIfEmpty(WINDOWS_TASK_FOLDER.to_string()),
        ]
    );
}

#[test]
fn uac_elevation_token_classification_win32_arg_quoting_and_plan_prevent_injection() {
    assert_eq!(classify_token_elevation(0), ElevationStatus::NotElevated);
    assert_eq!(classify_token_elevation(1), ElevationStatus::Elevated);

    // Microsoft CommandLineToArgvW quoting rules:
    assert_eq!(quote_win32_arg("install").unwrap(), "install");
    assert_eq!(quote_win32_arg("").unwrap(), "\"\"");
    assert_eq!(
        quote_win32_arg(r"C:\My Folder\deckboot.efi").unwrap(),
        r#""C:\My Folder\deckboot.efi""#
    );
    // Trailing backslash inside quoted string MUST be doubled so closing quote isn't escaped!
    assert_eq!(
        quote_win32_arg(r"C:\My Folder\").unwrap(),
        r#""C:\My Folder\\""#
    );
    // Embedded quote + preceding backslashes doubled
    assert_eq!(quote_win32_arg(r#"a\"b"#).unwrap(), r#""a\\\"b""#);
    // Rejects NUL and CR/LF control characters
    assert!(quote_win32_arg("bad\0arg").is_err());
    assert!(quote_win32_arg("bad\narg").is_err());
    assert!(quote_win32_arg("bad\rarg").is_err());

    let plan = build_uac_elevation_plan(
        r"C:\ProgramData\DeckBoot\deckboot-helper.exe",
        &WindowsCliCommand::Install {
            efi_source_path: r"C:\Users\Deck User\Downloads\deckboot.efi".to_string(),
            enable_boot_guard: true,
            config_path: Some(r"C:\Users\Deck User\deckboot.toml".to_string()),
        },
    )
    .unwrap();
    assert_eq!(plan.verb, "runas");
    assert_eq!(plan.file, r"C:\ProgramData\DeckBoot\deckboot-helper.exe");
    // Direct executable invocation — NEVER via cmd.exe or powershell!
    assert!(!plan.file.to_ascii_lowercase().contains("cmd"));
    assert!(!plan.parameters.contains("--elevate"));
    assert_eq!(
        plan.parameters,
        r#"install --efi "C:\Users\Deck User\Downloads\deckboot.efi" --enable-boot-guard --config "C:\Users\Deck User\deckboot.toml""#
    );
}

#[test]
fn windows_cli_parser_covers_all_whitelisted_subcommands_and_rejects_unknown_flags() {
    let args = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();

    assert_eq!(
        parse_windows_cli_args(&args(&["--version"])).unwrap(),
        WindowsCliAction::Version
    );
    assert_eq!(
        parse_windows_cli_args(&args(&["--help"])).unwrap(),
        WindowsCliAction::Help
    );

    let inv = parse_windows_cli_args(&args(&[
        "install",
        "--efi",
        r"C:\tmp\deckboot.efi",
        "--enable-boot-guard",
        "--elevate",
    ]))
    .unwrap();
    assert_eq!(
        inv,
        WindowsCliAction::Run {
            command: WindowsCliCommand::Install {
                efi_source_path: r"C:\tmp\deckboot.efi".to_string(),
                enable_boot_guard: true,
                config_path: None,
            },
            elevate_if_needed: true,
        }
    );

    let inv_guard =
        parse_windows_cli_args(&args(&["set-boot-guard", "--disable", "--elevate"])).unwrap();
    assert_eq!(
        inv_guard,
        WindowsCliAction::Run {
            command: WindowsCliCommand::SetBootGuard { enabled: false },
            elevate_if_needed: true,
        }
    );

    let inv_cfg = parse_windows_cli_args(&args(&[
        "write-config",
        "--config",
        r"C:\tmp\deckboot.toml",
    ]))
    .unwrap();
    assert_eq!(
        inv_cfg,
        WindowsCliAction::Run {
            command: WindowsCliCommand::WriteConfig {
                config_path: r"C:\tmp\deckboot.toml".to_string(),
            },
            elevate_if_needed: false,
        }
    );

    let inv_un = parse_windows_cli_args(&args(&["uninstall", "--keep-snapshots"])).unwrap();
    assert_eq!(
        inv_un,
        WindowsCliAction::Run {
            command: WindowsCliCommand::Uninstall {
                keep_snapshots: true,
            },
            elevate_if_needed: false,
        }
    );

    // Rejects unknown subcommands / conflicting flags / missing required args
    assert!(parse_windows_cli_args(&args(&["exec", "cmd.exe"])).is_err());
    assert!(parse_windows_cli_args(&args(&["install"])).is_err());
    assert!(parse_windows_cli_args(&args(&["set-boot-guard"])).is_err());
    assert!(parse_windows_cli_args(&args(&["set-boot-guard", "--enable", "--disable"])).is_err());
    assert!(parse_windows_cli_args(&args(&["write-config"])).is_err());

    // #11 Boot Guard, Diagnostics, Repair, Snapshot & Audit Log subcommands
    assert_eq!(
        parse_windows_cli_args(&args(&["boot-guard"])).unwrap(),
        WindowsCliAction::Run {
            command: WindowsCliCommand::BootGuard { force: false },
            elevate_if_needed: false,
        }
    );
    assert_eq!(
        parse_windows_cli_args(&args(&["boot-guard", "--force", "--elevate"])).unwrap(),
        WindowsCliAction::Run {
            command: WindowsCliCommand::BootGuard { force: true },
            elevate_if_needed: true,
        }
    );
    assert_eq!(
        parse_windows_cli_args(&args(&["diagnose"])).unwrap(),
        WindowsCliAction::Run {
            command: WindowsCliCommand::Diagnose,
            elevate_if_needed: false,
        }
    );
    assert_eq!(
        parse_windows_cli_args(&args(&["repair-steamos", "--confirm", "--elevate"])).unwrap(),
        WindowsCliAction::Run {
            command: WindowsCliCommand::RepairSteamOs { confirmed: true },
            elevate_if_needed: true,
        }
    );
    assert_eq!(
        parse_windows_cli_args(&args(&["snapshot", "create", "--reason", "before update"]))
            .unwrap(),
        WindowsCliAction::Run {
            command: WindowsCliCommand::SnapshotCreate {
                reason: Some("before update".to_string()),
            },
            elevate_if_needed: false,
        }
    );
    assert_eq!(
        parse_windows_cli_args(&args(&["snapshot", "list"])).unwrap(),
        WindowsCliAction::Run {
            command: WindowsCliCommand::SnapshotList,
            elevate_if_needed: false,
        }
    );
    assert_eq!(
        parse_windows_cli_args(&args(&[
            "snapshot",
            "rollback",
            "--id",
            "snap-123",
            "--confirm",
            "--elevate",
        ]))
        .unwrap(),
        WindowsCliAction::Run {
            command: WindowsCliCommand::SnapshotRollback {
                snapshot_id: "snap-123".to_string(),
                confirmed: true,
            },
            elevate_if_needed: true,
        }
    );
    assert_eq!(
        parse_windows_cli_args(&args(&["audit-log", "--limit", "25"])).unwrap(),
        WindowsCliAction::Run {
            command: WindowsCliCommand::ReadAuditLog { limit: Some(25) },
            elevate_if_needed: false,
        }
    );
    assert!(parse_windows_cli_args(&args(&["snapshot"])).is_err());
    assert!(parse_windows_cli_args(&args(&["snapshot", "rollback"])).is_err());
}

fn minimal_valid_uefi_pe(tag: &[u8]) -> Vec<u8> {
    let pe_offset: usize = 0x80;
    let opt_hdr_offset = pe_offset + 24;
    let total_len = (0x200 + tag.len()).max(1024);
    let mut buf = vec![0u8; total_len];
    buf[0..2].copy_from_slice(b"MZ");
    buf[0x3C..0x40].copy_from_slice(&(pe_offset as u32).to_le_bytes());
    buf[pe_offset..pe_offset + 4].copy_from_slice(b"PE\0\0");
    buf[pe_offset + 4..pe_offset + 6].copy_from_slice(&0x8664u16.to_le_bytes());
    buf[pe_offset + 20..pe_offset + 22].copy_from_slice(&0x0070u16.to_le_bytes());
    buf[opt_hdr_offset..opt_hdr_offset + 2].copy_from_slice(&0x020Bu16.to_le_bytes());
    buf[opt_hdr_offset + 68..opt_hdr_offset + 70].copy_from_slice(&10u16.to_le_bytes());
    buf[pe_offset + 6] = 1;
    buf[pe_offset + 22] = 2;
    buf[opt_hdr_offset + 16..opt_hdr_offset + 20].copy_from_slice(&0x1000u32.to_le_bytes());
    buf[opt_hdr_offset + 56..opt_hdr_offset + 60].copy_from_slice(&0x2000u32.to_le_bytes());
    buf[opt_hdr_offset + 60..opt_hdr_offset + 64].copy_from_slice(&0x200u32.to_le_bytes());
    let section = opt_hdr_offset + 0x70;
    buf[section..section + 5].copy_from_slice(b".text");
    buf[section + 12..section + 16].copy_from_slice(&0x1000u32.to_le_bytes());
    buf[section + 16..section + 20].copy_from_slice(&512u32.to_le_bytes());
    buf[section + 20..section + 24].copy_from_slice(&512u32.to_le_bytes());
    buf[section + 36..section + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
    buf[0x200..0x200 + tag.len()].copy_from_slice(tag);
    buf
}

struct MockWindowsFirmware {
    /// Stores variables keyed by Win32 braced GUID (`{...}`) and name, mirroring real Win32 NVRAM.
    vars: Mutex<BTreeMap<(String, String), EfiVarRecord>>,
    timeline: Arc<Mutex<Vec<String>>>,
    fail_boot_order_write: Mutex<bool>,
}

impl MockWindowsFirmware {
    fn new(timeline: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            vars: Mutex::new(BTreeMap::new()),
            timeline,
            fail_boot_order_write: Mutex::new(false),
        }
    }

    fn seed(&self, guid: &str, name: &str, attributes: u32, data: Vec<u8>) {
        let braced = format_win32_efi_guid(guid).unwrap();
        self.vars.lock().unwrap().insert(
            (braced, name.to_string()),
            EfiVarRecord { attributes, data },
        );
    }

    fn get_boot_order(&self) -> Vec<u16> {
        let rec = self
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootOrder")
            .unwrap()
            .expect("BootOrder present");
        decode_boot_order(&rec.data).unwrap()
    }
}

impl FirmwareBackend for MockWindowsFirmware {
    fn read_var(&self, guid: &str, name: &str) -> Result<Option<EfiVarRecord>, HelperError> {
        let braced = format_win32_efi_guid(guid)?;
        let _wide_name = to_wide_nul(name)?;
        let _wide_guid = to_wide_nul(&braced)?;

        let mut buf_len = INITIAL_FIRMWARE_VAR_BUF_BYTES;
        loop {
            let maybe = self
                .vars
                .lock()
                .unwrap()
                .get(&(braced.clone(), name.to_string()))
                .cloned();
            let Some(rec) = maybe else {
                assert_eq!(
                    classify_firmware_read_error(
                        WIN32_ERROR_ENVVAR_NOT_FOUND,
                        buf_len,
                        MAX_FIRMWARE_VAR_BUF_BYTES
                    ),
                    FirmwareReadAction::NotFound
                );
                return Ok(None);
            };
            if rec.data.len() > buf_len {
                match classify_firmware_read_error(
                    WIN32_ERROR_INSUFFICIENT_BUFFER,
                    buf_len,
                    MAX_FIRMWARE_VAR_BUF_BYTES,
                ) {
                    FirmwareReadAction::RetryWithSize(next) => {
                        buf_len = next;
                        continue;
                    }
                    FirmwareReadAction::IoError(detail) => {
                        return Err(HelperError::FirmwareIo { detail });
                    }
                    _ => unreachable!(),
                }
            }
            return Ok(Some(rec));
        }
    }

    fn write_var(
        &self,
        guid: &str,
        name: &str,
        attributes: u32,
        data: &[u8],
    ) -> Result<(), HelperError> {
        let braced = format_win32_efi_guid(guid)?;
        let _wide_name = to_wide_nul(name)?;
        let _wide_guid = to_wide_nul(&braced)?;
        if name == "BootOrder" && *self.fail_boot_order_write.lock().unwrap() {
            self.timeline
                .lock()
                .unwrap()
                .push("fw:write:BootOrder:FAIL".to_string());
            return Err(classify_firmware_write_error(
                WIN32_ERROR_INVALID_FUNCTION,
                name,
            ));
        }
        self.timeline
            .lock()
            .unwrap()
            .push(format!("fw:write:{name}"));
        self.vars.lock().unwrap().insert(
            (braced, name.to_string()),
            EfiVarRecord {
                attributes,
                data: data.to_vec(),
            },
        );
        Ok(())
    }

    fn delete_var(&self, guid: &str, name: &str) -> Result<(), HelperError> {
        let braced = format_win32_efi_guid(guid)?;
        self.timeline
            .lock()
            .unwrap()
            .push(format!("fw:delete:{name}"));
        self.vars
            .lock()
            .unwrap()
            .remove(&(braced, name.to_string()));
        Ok(())
    }

    fn list_boot_vars(&self) -> Result<Vec<u16>, HelperError> {
        let boot_order = self
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootOrder")?
            .and_then(|r| decode_boot_order(&r.data).ok())
            .unwrap_or_default();
        let boot_current = self
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootCurrent")?
            .filter(|r| r.data.len() == 2)
            .map(|r| u16::from_le_bytes([r.data[0], r.data[1]]));
        let boot_next = self
            .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "BootNext")?
            .filter(|r| r.data.len() == 2)
            .map(|r| u16::from_le_bytes([r.data[0], r.data[1]]));

        let probe_plan = build_boot_var_probe_plan(&boot_order, boot_current, boot_next);
        let mut found = Vec::new();
        for slot in probe_plan {
            let name = format_boot_var_name(slot);
            if self
                .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, &name)?
                .is_some()
            {
                found.push(slot);
            }
        }
        Ok(found)
    }
}

struct MockWindowsService {
    schedule_on_reboot: Mutex<bool>,
    base_dir: PathBuf,
    task_state: Mutex<TaskState>,
    registered_spec: Mutex<Option<BootGuardTaskSpec>>,
    timeline: Arc<Mutex<Vec<String>>>,
}

impl MockWindowsService {
    fn new(base_dir: PathBuf, timeline: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            base_dir,
            schedule_on_reboot: Mutex::new(false),
            task_state: Mutex::new(TaskState::Absent),
            registered_spec: Mutex::new(None),
            timeline,
        }
    }

    fn exe_path_str(&self) -> String {
        self.base_dir
            .join(WINDOWS_HELPER_EXE_NAME)
            .to_string_lossy()
            .into_owned()
    }

    fn apply_ops(&self, ops: Vec<TaskLifecycleOp>) -> Result<(), HelperError> {
        for op in ops {
            match op {
                TaskLifecycleOp::EnsureFolder(folder) => {
                    self.timeline
                        .lock()
                        .unwrap()
                        .push(format!("task:ensure_folder:{folder}"));
                }
                TaskLifecycleOp::RegisterTask(spec) => {
                    validate_boot_guard_task_spec(&spec)?;
                    self.timeline
                        .lock()
                        .unwrap()
                        .push(format!("task:register:enabled={}", spec.enabled));
                    *self.registered_spec.lock().unwrap() = Some(spec);
                }
                TaskLifecycleOp::SetEnabled(enabled) => {
                    self.timeline
                        .lock()
                        .unwrap()
                        .push(format!("task:set_enabled:{enabled}"));
                    if let Some(ref mut spec) = *self.registered_spec.lock().unwrap() {
                        spec.enabled = enabled;
                    }
                }
                TaskLifecycleOp::DeleteTask {
                    folder_path,
                    task_name,
                } => {
                    self.timeline
                        .lock()
                        .unwrap()
                        .push(format!("task:delete:{folder_path}\\{task_name}"));
                    *self.registered_spec.lock().unwrap() = None;
                }
                TaskLifecycleOp::DeleteFolderIfEmpty(folder) => {
                    self.timeline
                        .lock()
                        .unwrap()
                        .push(format!("task:delete_folder:{folder}"));
                }
            }
        }
        Ok(())
    }
}

impl ServiceBackend for MockWindowsService {
    fn state_dir(&self) -> Option<PathBuf> {
        Some(self.base_dir.join("state"))
    }
    fn audit_dir(&self) -> Option<PathBuf> {
        Some(self.base_dir.with_file_name("DeckBootAudit"))
    }
    fn snapshots_dir(&self) -> Option<PathBuf> {
        Some(self.base_dir.join("snapshots"))
    }
    fn deploy_helper_and_units(
        &self,
        enable_boot_guard: bool,
    ) -> Result<DeployedServiceInfo, HelperError> {
        fs::create_dir_all(self.base_dir.join("state")).map_err(|e| HelperError::ServiceIo {
            detail: e.to_string(),
        })?;
        fs::create_dir_all(self.base_dir.join("snapshots")).map_err(|e| {
            HelperError::ServiceIo {
                detail: e.to_string(),
            }
        })?;
        fs::write(self.base_dir.join(WINDOWS_HELPER_EXE_NAME), b"MZ_MOCK_EXE").map_err(|e| {
            HelperError::ServiceIo {
                detail: e.to_string(),
            }
        })?;

        let (ops, next_state) = plan_task_install(&self.exe_path_str(), enable_boot_guard)?;
        self.apply_ops(ops)?;
        *self.task_state.lock().unwrap() = next_state;

        Ok(DeployedServiceInfo {
            helper_dir: self.base_dir.to_string_lossy().into_owned(),
            units: vec![WINDOWS_TASK_FULL_PATH.to_string()],
            boot_guard_enabled: enable_boot_guard,
        })
    }

    fn set_boot_guard_enabled(&self, enabled: bool) -> Result<BootGuardReport, HelperError> {
        let cur = *self.task_state.lock().unwrap();
        let (ops, next_state) = plan_task_toggle(cur, &self.exe_path_str(), enabled)?;
        self.apply_ops(ops)?;
        *self.task_state.lock().unwrap() = next_state;
        Ok(BootGuardReport {
            config_synced: false,
            warning: None,
            enabled,
            unit_name: WINDOWS_TASK_FULL_PATH.to_string(),
        })
    }

    fn is_boot_guard_enabled(&self) -> Result<bool, HelperError> {
        Ok(matches!(
            *self.task_state.lock().unwrap(),
            TaskState::Registered { enabled: true }
        ))
    }

    fn remove_service_and_helper(
        &self,
        keep_snapshots: bool,
    ) -> Result<RemovedServiceInfo, HelperError> {
        let cur = *self.task_state.lock().unwrap();
        let had_task = matches!(cur, TaskState::Registered { .. });
        let (ops, next_state) = plan_task_uninstall(cur);
        self.apply_ops(ops)?;
        *self.task_state.lock().unwrap() = next_state;

        let snapshots_dir = self.base_dir.join("snapshots");
        let (removed_helper_dir, snapshots_preserved) = if keep_snapshots && snapshots_dir.exists()
        {
            let _ = fs::remove_file(self.base_dir.join(WINDOWS_HELPER_EXE_NAME));
            let _ = fs::remove_dir_all(self.base_dir.join("state"));
            (false, true)
        } else if *self.schedule_on_reboot.lock().unwrap() {
            (false, false)
        } else if self.base_dir.exists() {
            fs::remove_dir_all(&self.base_dir).map_err(|e| HelperError::ServiceIo {
                detail: e.to_string(),
            })?;
            (true, false)
        } else {
            (false, false)
        };

        Ok(RemovedServiceInfo {
            cleanup_pending_reboot: *self.schedule_on_reboot.lock().unwrap(),
            removed_units: if had_task {
                vec![WINDOWS_TASK_FULL_PATH.to_string()]
            } else {
                Vec::new()
            },
            removed_helper_dir,
            snapshots_preserved,
        })
    }
}

struct MockWindowsProbe {
    esp_mount: PathBuf,
    raw_volumes: Mutex<Vec<RawWindowsVolumeInfo>>,
}

impl HostProbe for MockWindowsProbe {
    fn probe_esp_candidates(&self) -> Result<Vec<HostEspCandidate>, HelperError> {
        // Run real Windows volume filtering logic, then map the validated volume onto our TempDir ESP
        let raw = self.raw_volumes.lock().unwrap().clone();
        let mut selected = deckboot_helper::windows_logic::windows_probe_candidates(&raw);
        for cand in &mut selected {
            let mount = if cand.part_label.as_deref() == Some("efi-A") {
                assert!(!cand.writable);
                self.esp_mount.join("efi-A")
            } else {
                self.esp_mount.clone()
            };
            cand.mount_path = mount.to_string_lossy().into_owned();
        }
        Ok(selected)
    }

    fn read_source_efi(&self, source_path: &str) -> Result<Vec<u8>, HelperError> {
        fs::read(source_path).map_err(|e| HelperError::InvalidEfiImage {
            detail: format!("failed to read {source_path}: {e}"),
        })
    }
}

struct MockWindowsPlatform {
    firmware: MockWindowsFirmware,
    esp: FsEspBackend,
    service: MockWindowsService,
    probe: MockWindowsProbe,
    timeline: Arc<Mutex<Vec<String>>>,
}

impl HelperPlatform for MockWindowsPlatform {
    const GUARD_LOADER_PATH: Option<&'static str> =
        Some(deckboot_helper::windows_logic::WINDOWS_LOADER_UEFI_PATH);
    type Firmware = MockWindowsFirmware;
    type Esp = FsEspBackend;
    type Service = MockWindowsService;
    type Probe = MockWindowsProbe;

    fn firmware(&self) -> &Self::Firmware {
        &self.firmware
    }

    fn esp(&self) -> &Self::Esp {
        &self.esp
    }

    fn service(&self) -> &Self::Service {
        &self.service
    }

    fn probe(&self) -> &Self::Probe {
        &self.probe
    }
}

fn setup_dual_boot_windows_env(tmp: &TempDir) -> (MockWindowsPlatform, PathBuf, PathBuf) {
    let esp_root = tmp.path().join("esp");
    let program_data_deckboot = tmp.path().join("ProgramData").join("DeckBoot");
    fs::create_dir_all(esp_root.join("EFI/Microsoft/Boot")).unwrap();
    fs::create_dir_all(esp_root.join("EFI/steamos")).unwrap();
    fs::create_dir_all(esp_root.join("EFI/BOOT")).unwrap();

    fs::write(
        esp_root.join("EFI/Microsoft/Boot/bootmgfw.efi"),
        minimal_valid_uefi_pe(b"WINDOWS_BOOTMGFW_NATIVE"),
    )
    .unwrap();
    fs::write(
        esp_root.join("EFI/steamos/steamcl.efi"),
        b"STEAMOS_STEAMCL_NATIVE",
    )
    .unwrap();
    fs::write(esp_root.join("EFI/BOOT/BOOTX64.EFI"), b"FALLBACK_BOOTX64").unwrap();

    let staged_efi = tmp.path().join("deckboot.efi");
    fs::write(&staged_efi, minimal_valid_uefi_pe(b"DECKBOOT_WIN_V1")).unwrap();

    let timeline = Arc::new(Mutex::new(Vec::new()));
    let fw = MockWindowsFirmware::new(Arc::clone(&timeline));
    fw.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "SecureBoot",
        EFI_VARIABLE_VOLATILE_BS_RT,
        vec![0],
    );
    fw.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "SetupMode",
        EFI_VARIABLE_VOLATILE_BS_RT,
        vec![1],
    );

    let hd =
        build_gpt_hd_device_path(1, 2048, 524_288, "e612f95e-1111-4222-8333-444455556666").unwrap();
    let win_opt = EfiLoadOption::new_active(
        "Windows Boot Manager",
        append_file_path_node_bytes(&hd, "\\EFI\\Microsoft\\Boot\\bootmgfw.efi").unwrap(),
        Vec::new(),
    );
    let steam_opt = EfiLoadOption::new_active(
        "SteamOS",
        append_file_path_node_bytes(&hd, "\\EFI\\steamos\\steamcl.efi").unwrap(),
        Vec::new(),
    );
    let usb_opt = EfiLoadOption::new_active("EFI USB Device", vec![0x7F, 0xFF, 0x04, 0x00], vec![]);

    fw.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        &format_boot_var_name(0x0000),
        EFI_VARIABLE_NV_BS_RT,
        win_opt.encode().unwrap(),
    );
    fw.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        &format_boot_var_name(0x0001),
        EFI_VARIABLE_NV_BS_RT,
        steam_opt.encode().unwrap(),
    );
    fw.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        &format_boot_var_name(0x2001),
        EFI_VARIABLE_NV_BS_RT,
        usb_opt.encode().unwrap(),
    );
    fw.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "BootOrder",
        EFI_VARIABLE_NV_BS_RT,
        encode_boot_order(&[0x0000, 0x0001, 0x2001]),
    );
    fw.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "BootCurrent",
        EFI_VARIABLE_VOLATILE_BS_RT,
        0x0000u16.to_le_bytes().to_vec(),
    );

    // Seed volatile Boot Handoff Metadata to verify Windows reads it properly in status()
    let handoff = BootHandoffPayload {
        version: "0.1.0".to_string(),
        source: HandoffSource::Chainload,
        loader_device_part_uuid: Some("e612f95e-1111-4222-8333-444455556666".to_string()),
        target_id: "windows".to_string(),
        target_part_uuid: Some("e612f95e-1111-4222-8333-444455556666".to_string()),
        time_init_usec: 120_000,
        time_exec_usec: 450_000,
        loader_features: 0,
    };
    for var in build_handoff_variables(&handoff) {
        fw.seed(var.vendor.guid_str(), var.name, var.attributes, var.data);
    }

    let raw_volumes = vec![
        // SteamOS A/B Slot EFI partitions must be rejected
        RawWindowsVolumeInfo {
            volume_guid_path: r"\\?\Volume{05020993-4754-4ec2-bc88-8d8a4379849e}\".to_string(),
            is_gpt: true,
            partition_type_guid: Some("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7".to_string()),
            partition_guid: Some("05020993-4754-4ec2-bc88-8d8a4379849e".to_string()),
            partition_name: Some("efi-A".to_string()),
            partition_number: 2,
            starting_offset_bytes: 526_336 * 512,
            partition_length_bytes: 65_536 * 512,
            bytes_per_sector: 512,
            free_bytes: 20 * 1024 * 1024,
            total_bytes: 32 * 1024 * 1024,
            read_only: false,
            drive_type: Some(WIN32_DRIVE_FIXED),
        },
        // Genuine internal GPT Host ESP
        RawWindowsVolumeInfo {
            volume_guid_path: r"\\?\Volume{e612f95e-1111-4222-8333-444455556666}\".to_string(),
            is_gpt: true,
            partition_type_guid: Some(GPT_ESP_TYPE_GUID.to_string()),
            partition_guid: Some("e612f95e-1111-4222-8333-444455556666".to_string()),
            partition_name: Some("esp".to_string()),
            partition_number: 1,
            starting_offset_bytes: 2048 * 512,
            partition_length_bytes: 524_288 * 512,
            bytes_per_sector: 512,
            free_bytes: 128 * 1024 * 1024,
            total_bytes: 256 * 1024 * 1024,
            read_only: false,
            drive_type: Some(WIN32_DRIVE_FIXED),
        },
    ];

    let platform = MockWindowsPlatform {
        firmware: fw,
        esp: FsEspBackend::new(),
        service: MockWindowsService::new(program_data_deckboot.clone(), Arc::clone(&timeline)),
        probe: MockWindowsProbe {
            esp_mount: esp_root.clone(),
            raw_volumes: Mutex::new(raw_volumes),
        },
        timeline,
    };

    (platform, esp_root, staged_efi)
}

#[test]
fn windows_helper_blocks_install_when_secure_boot_enabled_and_touches_nothing() {
    let tmp = TempDir::new().unwrap();
    let (platform, esp_root, staged_efi) = setup_dual_boot_windows_env(&tmp);
    platform.firmware.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "SecureBoot",
        EFI_VARIABLE_VOLATILE_BS_RT,
        vec![1],
    );
    let core = HelperCore::new(platform);

    let preflight = core.preflight().unwrap();
    assert!(!preflight.ok);
    assert_eq!(preflight.secure_boot_state, SecureBootState::Enabled);

    let err = core
        .install(InstallRequest {
            efi_source_path: staged_efi.to_string_lossy().into_owned(),
            enable_boot_guard: true,
            initial_config_toml: None,
        })
        .unwrap_err();
    assert!(matches!(err, HelperError::SecureBootEnabled { .. }));
    assert!(!esp_root.join("EFI/deckboot").exists());
    assert!(core.platform().timeline.lock().unwrap().is_empty());
}

#[test]
fn windows_helper_full_lifecycle_zero_overwrite_boot_guard_toggle_and_safe_restore_first_uninstall()
{
    let tmp = TempDir::new().unwrap();
    let (platform, esp_root, staged_efi) = setup_dual_boot_windows_env(&tmp);

    let h_bootmgfw = sha256_hex(&minimal_valid_uefi_pe(b"WINDOWS_BOOTMGFW_NATIVE"));
    let h_steamcl = sha256_hex(b"STEAMOS_STEAMCL_NATIVE");
    let h_bootx64 = sha256_hex(b"FALLBACK_BOOTX64");

    let core = HelperCore::new(platform);

    // Status before install reads volatile Boot Handoff Metadata cleanly
    let before = core.status().unwrap();
    assert!(!before.installed);
    assert!(before.handoff.booted_via_deckboot);
    assert_eq!(before.handoff.source.as_deref(), Some("chainload"));
    assert_eq!(before.handoff.target_id.as_deref(), Some("windows"));
    assert_eq!(before.handoff.time_exec_usec, Some(450_000));

    // Install with Boot Guard enabled
    let installed = core
        .install(InstallRequest {
            efi_source_path: staged_efi.to_string_lossy().into_owned(),
            enable_boot_guard: true,
            initial_config_toml: Some("schema_version = 1\ntimeout_secs = 5\n".to_string()),
        })
        .unwrap();
    assert_eq!(installed.deckboot_boot_num, 0x0002);
    assert_eq!(installed.boot_order, vec![0x0002, 0x0000, 0x0001, 0x2001]);
    assert!(installed.boot_guard_enabled);
    assert_eq!(installed.deployed_units, vec![WINDOWS_TASK_FULL_PATH]);

    let config = boot_config::BootConfig::from_toml_bytes(
        &fs::read(esp_root.join("EFI/deckboot/deckboot.toml")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        config.boot_guard_targets,
        [r"e612f95e-1111-4222-8333-444455556666:\EFI\MICROSOFT\BOOT\BOOTMGFW.EFI"]
    );

    // Verify scheduled task spec registered as battery-safe SYSTEM task
    let task_spec = core
        .platform()
        .service
        .registered_spec
        .lock()
        .unwrap()
        .clone()
        .expect("BootGuard task registered");
    assert!(!task_spec.disallow_start_if_on_batteries);
    assert!(!task_spec.stop_if_going_on_batteries);
    assert_eq!(task_spec.principal_user_id, WINDOWS_TASK_SYSTEM_ACCOUNT);
    assert!(task_spec.enabled);

    // Verify large firmware variable read triggers ERROR_INSUFFICIENT_BUFFER retry cleanly
    let large_payload = vec![0xABu8; 2048];
    core.platform().firmware.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "DeckBootLargeTestVar",
        EFI_VARIABLE_VOLATILE_BS_RT,
        large_payload.clone(),
    );
    let read_back = core
        .platform()
        .firmware
        .read_var(EFI_GLOBAL_VARIABLE_GUID_STR, "DeckBootLargeTestVar")
        .unwrap()
        .unwrap();
    assert_eq!(read_back.data, large_payload);

    // Toggle Boot Guard off and back on -> zero NVRAM mutations!
    core.platform().timeline.lock().unwrap().clear();
    let off = core.set_boot_guard(false).unwrap();
    assert!(!off.enabled);
    assert_eq!(off.unit_name, WINDOWS_TASK_FULL_PATH);
    assert!(!core.status().unwrap().boot_guard_enabled);

    let on = core.set_boot_guard(true).unwrap();
    assert!(on.enabled);
    assert!(core.status().unwrap().boot_guard_enabled);
    assert!(
        core.platform()
            .timeline
            .lock()
            .unwrap()
            .iter()
            .all(|op| !op.starts_with("fw:")),
        "toggling Boot Guard must not mutate NVRAM"
    );

    // Plant a snapshot + stale Ephemeral Boot Slot Boot0080
    let snap_file = core
        .platform()
        .service
        .base_dir
        .join("snapshots")
        .join("snap-win-001.json");
    fs::write(&snap_file, b"{\"id\":\"snap-win-001\"}").unwrap();

    let hd =
        build_gpt_hd_device_path(1, 2048, 524_288, "e612f95e-1111-4222-8333-444455556666").unwrap();
    let eph = EfiLoadOption::new_ephemeral(
        append_file_path_node_bytes(&hd, "\\EFI\\BOOT\\BOOTX64.EFI").unwrap(),
    );
    core.platform().firmware.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        &format_boot_var_name(0x0080),
        EFI_VARIABLE_NV_BS_RT,
        eph.encode().unwrap(),
    );

    // Inject BootOrder write failure: uninstall MUST abort before removing DeckBoot / ESP / task!
    core.platform().timeline.lock().unwrap().clear();
    *core
        .platform()
        .firmware
        .fail_boot_order_write
        .lock()
        .unwrap() = true;
    let err = core
        .uninstall(UninstallRequest {
            keep_snapshots: true,
        })
        .unwrap_err();
    assert!(matches!(err, HelperError::FirmwareIo { .. }));
    assert!(
        esp_root
            .join("EFI/deckboot")
            .join(DECKBOOT_EFI_FILENAME)
            .exists()
    );
    assert!(
        core.platform()
            .service
            .registered_spec
            .lock()
            .unwrap()
            .is_some()
    );

    // Now allow BootOrder write and verify strict restore-first order + keep_snapshots = true
    *core
        .platform()
        .firmware
        .fail_boot_order_write
        .lock()
        .unwrap() = false;
    core.platform().timeline.lock().unwrap().clear();

    let un1 = core
        .uninstall(UninstallRequest {
            keep_snapshots: true,
        })
        .unwrap();
    assert_eq!(un1.restored_boot_order, vec![0x0000, 0x0001, 0x2001]);
    assert_eq!(un1.removed_deckboot_boot_num, Some(0x0002));
    assert_eq!(un1.removed_ephemeral_boot_num, Some(0x0080));
    assert!(un1.removed_esp_dir);
    assert!(un1.snapshots_preserved);
    assert!(!un1.removed_helper_dir);
    assert!(snap_file.exists());
    assert!(!esp_root.join("EFI/deckboot").exists());

    // Verify strict ordering: BootOrder restore happened BEFORE Boot0002/Boot0080 delete AND BEFORE task delete!
    let ops = core.platform().timeline.lock().unwrap().clone();
    let idx_restore = ops.iter().position(|s| s == "fw:write:BootOrder").unwrap();
    let idx_del_db = ops.iter().position(|s| s == "fw:delete:Boot0002").unwrap();
    let idx_del_task = ops
        .iter()
        .position(|s| s == r"task:delete:\DeckBoot\BootGuard")
        .unwrap();
    let idx_del_folder = ops
        .iter()
        .position(|s| s == r"task:delete_folder:\DeckBoot")
        .unwrap();
    assert!(idx_restore < idx_del_db);
    assert!(idx_del_db < idx_del_task);
    assert!(idx_del_task < idx_del_folder);

    // Re-install and uninstall with keep_snapshots = false -> ProgramData\DeckBoot fully removed
    core.install(InstallRequest {
        efi_source_path: staged_efi.to_string_lossy().into_owned(),
        enable_boot_guard: false,
        initial_config_toml: None,
    })
    .unwrap();
    let un2 = core
        .uninstall(UninstallRequest {
            keep_snapshots: false,
        })
        .unwrap();
    assert!(!un2.snapshots_preserved);
    assert!(un2.removed_helper_dir);
    assert!(!core.platform().service.base_dir.exists());

    // Native BootOrder intact and ALL THREE native OS EFI files byte-for-byte untouched!
    assert_eq!(
        core.platform().firmware.get_boot_order(),
        vec![0x0000, 0x0001, 0x2001]
    );
    assert_eq!(
        sha256_hex(&fs::read(esp_root.join("EFI/Microsoft/Boot/bootmgfw.efi")).unwrap()),
        h_bootmgfw
    );
    assert_eq!(
        sha256_hex(&fs::read(esp_root.join("EFI/steamos/steamcl.efi")).unwrap()),
        h_steamcl
    );
    assert_eq!(
        sha256_hex(&fs::read(esp_root.join("EFI/BOOT/BOOTX64.EFI")).unwrap()),
        h_bootx64
    );
}

#[test]
fn static_audit_forbids_bcdedit_schtasks_and_mountvol_in_helper_source() {
    fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(rd) = fs::read_dir(dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect_rs_files(&path, out);
                } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(path);
                }
            }
        }
    }

    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_dir, &mut files);
    assert!(!files.is_empty());

    let forbidden = ["bcdedit", "schtasks", "mountvol"];
    for file in &files {
        let content = fs::read_to_string(file).unwrap();
        let lower = content.to_ascii_lowercase();
        for tool in forbidden {
            assert!(
                !lower.contains(tool),
                "ADR-0003 violation: forbidden external tool reference '{tool}' found in {}",
                file.display()
            );
        }
        // Windows modules must NEVER spawn child processes via std::process::Command
        let rel = file.strip_prefix(&src_dir).unwrap().to_string_lossy();
        if rel.starts_with("windows") {
            assert!(
                !content.contains("std::process::Command") && !content.contains("Command::new"),
                "ADR-0003 violation: Windows module {} must use native Win32/COM APIs, not std::process::Command",
                file.display()
            );
        }
    }
}

#[test]
fn windows_helper_uninstall_refuses_when_no_valid_native_os_entry_exists() {
    let tmp = TempDir::new().unwrap();
    let (platform, esp_root, _staged_efi) = setup_dual_boot_windows_env(&tmp);

    // Replace NVRAM boot entries so ONLY DeckBoot + Insyde generic USB entry remain
    platform.firmware.vars.lock().unwrap().clear();
    platform.firmware.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "SecureBoot",
        EFI_VARIABLE_VOLATILE_BS_RT,
        vec![0],
    );
    let hd =
        build_gpt_hd_device_path(1, 2048, 524_288, "e612f95e-1111-4222-8333-444455556666").unwrap();
    let db_opt = EfiLoadOption::new_active(
        "DeckBoot",
        append_file_path_node_bytes(&hd, DECKBOOT_EFI_UEFI_PATH).unwrap(),
        Vec::new(),
    );
    let usb_opt = EfiLoadOption::new_active("EFI USB Device", vec![0x7F, 0xFF, 0x04, 0x00], vec![]);
    platform.firmware.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        &format_boot_var_name(0x0002),
        EFI_VARIABLE_NV_BS_RT,
        db_opt.encode().unwrap(),
    );
    platform.firmware.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        &format_boot_var_name(0x2001),
        EFI_VARIABLE_NV_BS_RT,
        usb_opt.encode().unwrap(),
    );
    platform.firmware.seed(
        EFI_GLOBAL_VARIABLE_GUID_STR,
        "BootOrder",
        EFI_VARIABLE_NV_BS_RT,
        encode_boot_order(&[0x0002, 0x2001]),
    );

    fs::create_dir_all(esp_root.join("EFI/deckboot")).unwrap();
    fs::write(
        esp_root.join("EFI/deckboot").join(DECKBOOT_EFI_FILENAME),
        minimal_valid_uefi_pe(b"DECKBOOT_ONLY"),
    )
    .unwrap();
    platform.service.deploy_helper_and_units(true).unwrap();
    platform.timeline.lock().unwrap().clear();

    let core = HelperCore::new(platform);
    let err = core
        .uninstall(UninstallRequest {
            keep_snapshots: false,
        })
        .unwrap_err();
    assert!(matches!(err, HelperError::NoNativeBootEntry { .. }));
    assert!(core.platform().timeline.lock().unwrap().is_empty());
    assert!(
        esp_root
            .join("EFI/deckboot")
            .join(DECKBOOT_EFI_FILENAME)
            .exists()
    );
    assert!(
        core.platform()
            .service
            .registered_spec
            .lock()
            .unwrap()
            .is_some()
    );
}

#[test]
fn windows_probe_keeps_ab_slots_visible_only_to_readonly_diagnostics() {
    let tmp = TempDir::new().unwrap();
    let (platform, esp_root, staged) = setup_dual_boot_windows_env(&tmp);
    let core = HelperCore::new(platform);
    core.install(InstallRequest {
        efi_source_path: staged.display().to_string(),
        enable_boot_guard: true,
        initial_config_toml: None,
    })
    .unwrap();
    let misplaced = esp_root.join("efi-A/EFI/deckboot");
    fs::create_dir_all(&misplaced).unwrap();
    fs::write(misplaced.join("deckboot.efi"), b"misinstalled").unwrap();
    let diag = core.run_diagnostics().unwrap();
    assert!(diag.has_code(deckboot_helper::DiagnosticCode::MisinstalledOnAbSlotEfi));
    assert!(core.run_boot_guard(false).unwrap().blocked);
    assert_eq!(
        fs::read(misplaced.join("deckboot.efi")).unwrap(),
        b"misinstalled"
    );
}

#[test]
fn windows_guard_confirms_a_bootnext_target_only_when_bootcurrent_is_windows() {
    let tmp = TempDir::new().unwrap();
    let (platform, esp_root, staged) = setup_dual_boot_windows_env(&tmp);
    let core = HelperCore::new(platform);
    core.install(InstallRequest {
        efi_source_path: staged.display().to_string(),
        enable_boot_guard: true,
        initial_config_toml: None,
    })
    .unwrap();
    let fw = core.platform().firmware();
    for name in [
        boot_config::handoff::DECKBOOT_VAR_TARGET_ID,
        boot_config::handoff::DECKBOOT_VAR_VERSION,
        boot_config::handoff::DECKBOOT_VAR_SOURCE,
    ] {
        fw.delete_var(boot_config::handoff::DECKBOOT_HANDOFF_VENDOR_GUID_STR, name)
            .unwrap();
    }
    let state_path = esp_root.join("EFI/deckboot/state.bin");
    let target = r"e612f95e-1111-4222-8333-444455556666:\EFI\MICROSOFT\BOOT\BOOTMGFW.EFI";
    let pending = boot_config::BootLoopState::idle().arm_for_guarded_auto_boot(target, true);
    fs::write(&state_path, pending.encode()).unwrap();
    let set_current = |n: u16| {
        fw.seed(
            EFI_GLOBAL_VARIABLE_GUID_STR,
            "BootCurrent",
            EFI_VARIABLE_VOLATILE_BS_RT,
            n.to_le_bytes().to_vec(),
        )
    };
    set_current(1);
    assert!(!core.run_boot_guard(false).unwrap().state_bin_confirmed);
    assert_eq!(fs::read(&state_path).unwrap(), pending.encode());
    set_current(0);
    assert!(core.run_boot_guard(false).unwrap().state_bin_confirmed);
    assert_eq!(
        boot_config::BootLoopState::decode(&fs::read(state_path).unwrap())
            .unwrap()
            .status,
        boot_config::BootLoopStateStatus::Confirmed
    );
}

#[test]
fn windows_preflight_does_not_promote_another_esp_when_same_disk_metadata_is_uncertain() {
    for reverse in [false, true] {
        for drive_type in [None, Some(0), Some(WIN32_DRIVE_FIXED)] {
            let temp = TempDir::new().unwrap();
            let (platform, _, _) = setup_dual_boot_windows_env(&temp);
            {
                let mut raw = platform.probe.raw_volumes.lock().unwrap();
                let mut other = raw[1].clone();
                other.drive_type = drive_type;
                other.partition_guid = Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".into());
                other.volume_guid_path =
                    r"\\?\Volume{aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee}\".into();
                other.partition_number = 4;
                other.read_only = true;
                raw.push(other);
                if reverse {
                    raw.reverse();
                }
            }
            let preflight = HelperCore::new(platform).preflight().unwrap();
            assert!(!preflight.ok && preflight.host_esp.is_none());
        }
    }
}

#[test]
fn windows_deferred_uninstall_distinguishes_pending_reboot_in_reply_and_audit() {
    let tmp = TempDir::new().unwrap();
    let (platform, _, staged_efi) = setup_dual_boot_windows_env(&tmp);
    let core = HelperCore::new(platform);
    core.install(InstallRequest {
        efi_source_path: staged_efi.to_string_lossy().into_owned(),
        enable_boot_guard: true,
        initial_config_toml: None,
    })
    .unwrap();
    *core.platform().service.schedule_on_reboot.lock().unwrap() = true;
    let report = core
        .uninstall(UninstallRequest {
            keep_snapshots: false,
        })
        .unwrap();
    assert!(!report.removed_helper_dir);
    assert!(core.platform().service.base_dir.exists());
    assert_eq!(
        serde_json::to_value(&report).unwrap()["cleanup_pending_reboot"],
        true
    );
    let audit = core.read_audit_log(Some(1)).unwrap();
    assert!(
        audit.records[0]
            .changes
            .iter()
            .any(|line| line.contains("cleanup_pending_reboot=true"))
    );
}

#[test]
fn system_task_never_uses_environment_expansion_or_ambiguous_program_data() {
    for invalid in [
        r"C:\Temp\%USERPROFILE%",
        r"C:\ProgramData:alias",
        r"C:\ProgramData.",
        r"C:\ProgramData \folder",
        r"C:\\ProgramData",
        r"C:\",
    ] {
        assert!(resolve_program_data_paths(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn enabling_guard_replaces_an_unverified_registered_action_with_the_known_helper() {
    let exe = r"C:\ProgramData\DeckBoot\deckboot-helper.exe";
    let (ops, _) = plan_task_toggle(TaskState::Registered { enabled: false }, exe, true).unwrap();
    assert!(
        ops.iter()
            .any(|op| matches!(op,TaskLifecycleOp::RegisterTask(spec)
        if spec.exec_path == exe && spec.enabled && spec.exec_arguments=="boot-guard"))
    );
}

#[cfg(windows)]
#[test]
fn windows_scheduler_refuses_a_preexisting_non_directory_install_root() {
    use deckboot_helper::windows::WindowsTaskSchedulerBackend;
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("DeckBoot");
    fs::write(&root, b"foreign").unwrap();
    let backend = WindowsTaskSchedulerBackend::with_program_data_root(tmp.path().to_str().unwrap());
    assert!(backend.install_paths().is_err());
    assert_eq!(fs::read(&root).unwrap(), b"foreign");
}

#[cfg(windows)]
#[test]
fn windows_efi_source_requires_a_bounded_regular_file() {
    let tmp = TempDir::new().unwrap();
    let source = tmp.path().join("staged.efi");
    let payload = minimal_valid_uefi_pe(b"source");
    fs::write(&source, &payload).unwrap();
    let probe = deckboot_helper::windows::WindowsEspProbe::new();
    let read = || probe.read_source_efi(source.to_str().unwrap());
    assert_eq!(read().unwrap(), payload);
    assert!(probe.read_source_efi(tmp.path().to_str().unwrap()).is_err());
    fs::File::create(&source)
        .unwrap()
        .set_len(deckboot_helper::MAX_EFI_BYTES as u64 + 1)
        .unwrap();
    assert!(read().is_err());
}
