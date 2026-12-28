use boot_config::{BootConfig, LoadedConfig, RotationSetting};
use boot_render::{PanelRotation, card_hit_index, render_ascii_emergency_text};
use deckboot_efi::discovery::{
    BootTarget, DiscoveryReport, MediaKind, PartitionIdentity, ScanMode, TargetKind,
};
use deckboot_efi::menu::{
    HID_BTN_A, HID_BTN_DPAD_DOWN, HID_BTN_DPAD_UP, HID_BTN_START, HID_BTN_X, HID_BTN_Y,
    HidDpadDecoder, MenuAction, MenuController, MenuInputEvent, PointerNavFilter, RawUefiKey,
    RenderMode, SCAN_CODE_DOWN, SCAN_CODE_ESCAPE, SCAN_CODE_F2, SCAN_CODE_F5, SCAN_CODE_UP,
    SCAN_CODE_VOLUME_DOWN, SCAN_CODE_VOLUME_UP, extract_smbios_product_name, normalize_key,
    normalize_touch_to_logical, parse_smbios3_entry_point, parse_smbios21_entry_point,
};

fn make_target(
    id: &str,
    label: &str,
    kind: TargetKind,
    media: MediaKind,
    path: &str,
) -> BootTarget {
    BootTarget {
        id: String::from(id),
        label: String::from(label),
        detail: None,
        kind,
        media,
        file_path: String::from(path),
        canonical_path_key: path.to_ascii_uppercase(),
        partition: PartitionIdentity {
            volume_key: String::from("esp"),
            part_uuid: None,
            part_uuid_str: None,
            part_label: Some(String::from("esp")),
            partition_number: Some(1),
            partition_start: Some(2048),
            partition_size: Some(524288),
            is_gpt: true,
            is_esp: true,
            device_path_bytes: Vec::new(),
            device_path_text: None,
        },
    }
}

fn sample_report(mode: ScanMode, include_usb: bool) -> DiscoveryReport {
    let mut targets = vec![
        make_target(
            "esp:\\EFI\\STEAMOS\\STEAMCL.EFI",
            "SteamOS",
            TargetKind::SteamOs,
            MediaKind::Internal,
            "\\EFI\\steamos\\steamcl.efi",
        ),
        make_target(
            "esp:\\EFI\\MICROSOFT\\BOOT\\BOOTMGFW.EFI",
            "Windows Boot Manager",
            TargetKind::Windows,
            MediaKind::Internal,
            "\\EFI\\Microsoft\\Boot\\bootmgfw.efi",
        ),
        make_target(
            "esp:\\EFI\\LINUX\\ARCH-LINUX.EFI",
            "Arch Linux",
            TargetKind::UapiUki,
            MediaKind::SdCard,
            "\\EFI\\Linux\\arch-linux.efi",
        ),
    ];
    if include_usb {
        targets.push(make_target(
            "usb:\\EFI\\BOOT\\BOOTX64.EFI",
            "LIVE_USB (UEFI Fallback)",
            TargetKind::Fallback,
            MediaKind::External,
            "\\EFI\\BOOT\\BOOTX64.EFI",
        ));
    }
    DiscoveryReport {
        scan_mode: mode,
        connect_controller_invoked: mode == ScanMode::Deep,
        connected_controller_count: if mode == ScanMode::Deep { 12 } else { 0 },
        volumes_inspected: if include_usb { 2 } else { 1 },
        volumes_excluded_ab_slot: 2,
        targets,
        warnings: Vec::new(),
    }
}

#[test]
fn graphical_controller_selects_configured_default_and_handles_all_navigation_actions() {
    let cfg = BootConfig {
        default_target: Some(String::from("esp:\\EFI\\MICROSOFT\\BOOT\\BOOTMGFW.EFI")),
        timeout_secs: 5,
        rotation: RotationSetting::Deg90,
        bootnext_targets: vec![String::from("esp:\\EFI\\LINUX\\ARCH-LINUX.EFI")],
        ..BootConfig::default()
    };

    let mut ctrl = MenuController::new(
        LoadedConfig::Graphical(cfg),
        sample_report(ScanMode::Fast, false),
        true,
    );

    assert_eq!(*ctrl.mode(), RenderMode::Graphical);
    assert!(!ctrl.is_emergency_ascii());
    assert_eq!(ctrl.selected_index(), 1);
    assert_eq!(
        ctrl.selected_target().unwrap().label,
        "Windows Boot Manager"
    );
    assert_eq!(ctrl.countdown_secs(), Some(5));
    assert_eq!(ctrl.rotation_setting(), RotationSetting::Deg90);

    // MoveDown cancels countdown and advances to Arch Linux (which has BootNext pre-enabled).
    assert_eq!(
        ctrl.handle_input(MenuInputEvent::MoveDown),
        MenuAction::Redraw
    );
    assert_eq!(ctrl.countdown_secs(), None);
    assert_eq!(ctrl.selected_index(), 2);
    assert!(ctrl.is_bootnext_enabled("esp:\\EFI\\LINUX\\ARCH-LINUX.EFI"));

    // MoveDown wraps back to index 0 (SteamOS).
    assert_eq!(
        ctrl.handle_input(MenuInputEvent::MoveDown),
        MenuAction::Redraw
    );
    assert_eq!(ctrl.selected_index(), 0);
    assert!(!ctrl.is_bootnext_enabled("esp:\\EFI\\STEAMOS\\STEAMCL.EFI"));

    // ToggleBootNext enables BootNext on SteamOS and emits graphical view badge.
    assert_eq!(
        ctrl.handle_input(MenuInputEvent::ToggleBootNext),
        MenuAction::Redraw
    );
    assert!(ctrl.is_bootnext_enabled("esp:\\EFI\\STEAMOS\\STEAMCL.EFI"));
    let view = ctrl.build_graphical_view("0.1.0", Some(String::from("800x1280 (90 deg CW)")));
    assert!(view.entries[0].bootnext_enabled);
    assert!(view.entries[1].is_default);

    // Deep scan requests firmware reconnect and preserves currently selected target when refreshed.
    assert_eq!(
        ctrl.handle_input(MenuInputEvent::DeepScan),
        MenuAction::RequestDeepScan
    );
    ctrl.apply_discovery_report(sample_report(ScanMode::Deep, true));
    assert_eq!(ctrl.targets().len(), 4);
    assert_eq!(ctrl.last_scan_mode(), ScanMode::Deep);
    assert_eq!(ctrl.selected_index(), 0);

    // BIOS setup action.
    assert_eq!(
        ctrl.handle_input(MenuInputEvent::EnterBios),
        MenuAction::RequestBiosSetup
    );

    // Confirm returns the selected BootTarget along with its BootNext flag.
    match ctrl.handle_input(MenuInputEvent::Confirm) {
        MenuAction::BootTarget {
            target,
            use_bootnext,
        } => {
            assert_eq!(target.label, "SteamOS");
            assert!(use_bootnext);
        }
        other => panic!("expected BootTarget action, got {other:?}"),
    }
}

#[test]
fn corrupt_or_missing_config_and_missing_gop_unconditionally_degrade_to_ascii_emergency() {
    // Case A: Corrupt TOML config -> ASCII emergency mode, countdown disabled, targets still bootable.
    let loaded = LoadedConfig::from_raw_result(Ok(b"schema_version = 999\n".to_vec()));
    let mut ctrl = MenuController::new(loaded, sample_report(ScanMode::Fast, false), true);
    assert!(ctrl.is_emergency_ascii());
    assert_eq!(ctrl.countdown_secs(), None);
    assert_eq!(ctrl.tick_countdown_second(), MenuAction::None);

    let ascii = ctrl.build_ascii_view("0.1.0");
    let text = render_ascii_emergency_text(&ascii).join("\n");
    assert!(text.contains("schema_version=999"));
    assert!(text.contains("SteamOS"));
    assert!(text.contains("Windows Boot Manager"));

    // User can still navigate, toggle BootNext, and boot any discovered target in emergency mode.
    assert_eq!(
        ctrl.handle_input(MenuInputEvent::MoveDown),
        MenuAction::Redraw
    );
    assert_eq!(
        ctrl.handle_input(MenuInputEvent::ToggleBootNext),
        MenuAction::Redraw
    );
    match ctrl.handle_input(MenuInputEvent::Confirm) {
        MenuAction::BootTarget {
            target,
            use_bootnext,
        } => {
            assert_eq!(target.label, "Windows Boot Manager");
            assert!(use_bootnext);
        }
        other => panic!("expected BootTarget in emergency mode, got {other:?}"),
    }

    // Case B: Valid config but GOP unavailable -> degrades cleanly to ASCII emergency.
    let ctrl_no_gop = MenuController::new(
        LoadedConfig::Graphical(BootConfig::default()),
        sample_report(ScanMode::Fast, false),
        false,
    );
    assert!(ctrl_no_gop.is_emergency_ascii());
    assert_eq!(ctrl_no_gop.countdown_secs(), None);
}

#[test]
fn countdown_ticks_to_auto_boot_unless_paused_or_cancelled() {
    let cfg = BootConfig {
        timeout_secs: 2,
        ..BootConfig::default()
    };
    let mut ctrl = MenuController::new(
        LoadedConfig::Graphical(cfg),
        sample_report(ScanMode::Fast, false),
        true,
    );
    assert_eq!(ctrl.tick_countdown_second(), MenuAction::Redraw);
    assert_eq!(ctrl.countdown_secs(), Some(1));
    match ctrl.tick_countdown_second() {
        MenuAction::BootTarget {
            target,
            use_bootnext,
        } => {
            assert_eq!(target.label, "SteamOS");
            assert!(!use_bootnext);
        }
        other => panic!("expected auto-boot at 0s, got {other:?}"),
    }

    // Pause countdown hook (for #8 Boot-Loop Guard).
    let cfg2 = BootConfig {
        timeout_secs: 5,
        ..BootConfig::default()
    };
    let mut ctrl2 = MenuController::new(
        LoadedConfig::Graphical(cfg2),
        sample_report(ScanMode::Fast, false),
        true,
    );
    ctrl2.pause_countdown("Previous boot did not complete");
    assert_eq!(ctrl2.countdown_secs(), None);
    assert_eq!(ctrl2.tick_countdown_second(), MenuAction::None);
    assert!(
        ctrl2
            .banner()
            .unwrap()
            .text
            .contains("Previous boot did not complete")
    );
}

#[test]
fn normalizes_uefi_keys_pointer_touch_rotation_and_usb_hid_fallback() {
    assert_eq!(
        normalize_key(RawUefiKey::Special(SCAN_CODE_UP)),
        Some(MenuInputEvent::MoveUp)
    );
    assert_eq!(
        normalize_key(RawUefiKey::Special(SCAN_CODE_DOWN)),
        Some(MenuInputEvent::MoveDown)
    );
    assert_eq!(
        normalize_key(RawUefiKey::Special(SCAN_CODE_VOLUME_UP)),
        Some(MenuInputEvent::MoveUp)
    );
    assert_eq!(
        normalize_key(RawUefiKey::Special(SCAN_CODE_VOLUME_DOWN)),
        Some(MenuInputEvent::MoveDown)
    );
    assert_eq!(
        normalize_key(RawUefiKey::Printable(u16::from(b'\r'))),
        Some(MenuInputEvent::Confirm)
    );
    assert_eq!(
        normalize_key(RawUefiKey::Printable(u16::from(b'r'))),
        Some(MenuInputEvent::DeepScan)
    );
    assert_eq!(
        normalize_key(RawUefiKey::Special(SCAN_CODE_F5)),
        Some(MenuInputEvent::DeepScan)
    );
    assert_eq!(
        normalize_key(RawUefiKey::Printable(u16::from(b'b'))),
        Some(MenuInputEvent::ToggleBootNext)
    );
    assert_eq!(
        normalize_key(RawUefiKey::Special(SCAN_CODE_F2)),
        Some(MenuInputEvent::EnterBios)
    );
    assert_eq!(
        normalize_key(RawUefiKey::Special(SCAN_CODE_ESCAPE)),
        Some(MenuInputEvent::CancelCountdown)
    );

    // Debounced pointer vertical scroll + rising-edge left click.
    let mut ptr = PointerNavFilter::new(100);
    assert_eq!(ptr.feed(40, false), None);
    assert_eq!(ptr.feed(70, false), Some(MenuInputEvent::MoveDown));
    assert_eq!(ptr.feed(-110, false), Some(MenuInputEvent::MoveUp));
    assert_eq!(ptr.feed(0, true), Some(MenuInputEvent::Confirm));
    assert_eq!(ptr.feed(0, true), None); // held button does not repeat
    assert_eq!(ptr.feed(0, false), None);

    // Rotated 800x1280 Steam Deck touchscreen tap maps cleanly back to logical 1280x800 card hit.
    let ctrl = MenuController::new(
        LoadedConfig::Graphical(BootConfig::default()),
        sample_report(ScanMode::Fast, false),
        true,
    );
    let view = ctrl.build_graphical_view("0.1.0", None);
    // Card 0 center in logical 1280x800 is around (640, 236) when banner is present.
    let (px, py) = PanelRotation::Deg90Cw
        .map_logical_to_physical(640, 236, 800, 1280)
        .unwrap();
    let logical = normalize_touch_to_logical(
        u64::from(px),
        u64::from(py),
        0,
        799,
        0,
        1279,
        800,
        1280,
        PanelRotation::Deg90Cw,
    )
    .unwrap();
    assert_eq!(logical, (640, 236));
    assert_eq!(
        card_hit_index(&view, 1280, 800, logical.0, logical.1),
        Some(0)
    );

    // USB HID fallback rising-edge decoder.
    let mut hid = HidDpadDecoder::default();
    assert_eq!(
        hid.decode_buttons(HID_BTN_DPAD_DOWN),
        Some(MenuInputEvent::MoveDown)
    );
    assert_eq!(hid.decode_buttons(HID_BTN_DPAD_DOWN), None); // held
    assert_eq!(hid.decode_buttons(0), None);
    assert_eq!(
        hid.decode_buttons(HID_BTN_DPAD_UP),
        Some(MenuInputEvent::MoveUp)
    );
    assert_eq!(hid.decode_buttons(HID_BTN_A), Some(MenuInputEvent::Confirm));
    assert_eq!(
        hid.decode_buttons(HID_BTN_X),
        Some(MenuInputEvent::DeepScan)
    );
    assert_eq!(
        hid.decode_buttons(HID_BTN_Y),
        Some(MenuInputEvent::ToggleBootNext)
    );
    assert_eq!(
        hid.decode_buttons(HID_BTN_START),
        Some(MenuInputEvent::EnterBios)
    );
}

#[test]
fn parses_smbios_entry_points_and_extracts_steam_deck_product_name() {
    // Build valid SMBIOS 3.0 entry point header (24 bytes, checksum = 0).
    let mut ep3 = [0u8; 24];
    ep3[0..5].copy_from_slice(b"_SM3_");
    ep3[6] = 24;
    ep3[12..16].copy_from_slice(&128u32.to_le_bytes());
    ep3[16..24].copy_from_slice(&0x1000_0000u64.to_le_bytes());
    let sum3 = ep3.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    ep3[5] = 0u8.wrapping_sub(sum3);
    let span3 = parse_smbios3_entry_point(&ep3).expect("valid SMBIOS 3.0 entry point");
    assert_eq!(span3.table_address, 0x1000_0000);
    assert_eq!(span3.table_length, 128);
    assert!(parse_smbios3_entry_point(&[0u8; 10]).is_none());

    // Build valid SMBIOS 2.1 entry point header (31 bytes, both checksums = 0).
    let mut ep2 = [0u8; 31];
    ep2[0..4].copy_from_slice(b"_SM_");
    ep2[5] = 31;
    ep2[16..21].copy_from_slice(b"_DMI_");
    ep2[22..24].copy_from_slice(&64u16.to_le_bytes());
    ep2[24..28].copy_from_slice(&0x2000_0000u32.to_le_bytes());
    let dmi_sum = ep2[16..31].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    ep2[21] = 0u8.wrapping_sub(dmi_sum);
    let full_sum = ep2.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    ep2[4] = 0u8.wrapping_sub(full_sum);
    let span2 = parse_smbios21_entry_point(&ep2).expect("valid SMBIOS 2.1 entry point");
    assert_eq!(span2.table_address, 0x2000_0000);
    assert_eq!(span2.table_length, 64);

    // Type 1 table carrying Valve / Galileo strings.
    let mut table = Vec::new();
    table.extend_from_slice(&[1, 8, 0x01, 0x00, 1, 2, 0, 0]);
    table.extend_from_slice(b"Valve\0Galileo\0\0");
    table.extend_from_slice(&[127, 4, 0x02, 0x00, 0, 0]);
    assert_eq!(
        extract_smbios_product_name(&table).as_deref(),
        Some("Galileo")
    );
}
#[test]
fn review_invalid_toml_must_not_arm_countdown() {
    let invalid = b"schema_version = 1\ntimeout_secs = 01\n".to_vec();
    assert!(matches!(
        LoadedConfig::from_raw_result(Ok(invalid)),
        LoadedConfig::EmergencyAscii { .. }
    ));
}

#[test]
fn explicit_unverified_bundle_disables_graphics_and_countdown_but_keeps_manual_boot() {
    let bytes = b"schema_version = 1\ntimeout_secs = 3\n[theme]\nbundle_dir = 'themes/missing'\n";
    let mut ctrl = MenuController::new(
        LoadedConfig::from_raw_result(Ok(bytes.to_vec())),
        sample_report(ScanMode::Fast, false),
        true,
    );
    assert!(ctrl.is_emergency_ascii());
    assert_eq!(ctrl.countdown_secs(), None);
    assert!(matches!(
        ctrl.handle_input(MenuInputEvent::Confirm),
        MenuAction::BootTarget { .. }
    ));
}
#[test]
fn review_no_automatic_unrelated_os_when_configured_default_missing() {
    let cfg = BootConfig {
        default_target: Some(r"usb:\EFI\BOOT\BOOTX64.EFI".into()),
        timeout_secs: 1,
        ..BootConfig::default()
    };
    let mut ctrl = MenuController::new(
        LoadedConfig::Graphical(cfg),
        sample_report(ScanMode::Fast, false),
        true,
    );
    if let MenuAction::BootTarget { target, .. } = ctrl.tick_countdown_second() {
        panic!("unexpected auto boot into {}", target.label);
    }
}

#[test]
fn bootnext_after_failure_stays_on_failed_target_even_if_order_changed() {
    let failed = r"esp:\EFI\MICROSOFT\BOOT\BOOTMGFW.EFI";
    let mut report = sample_report(ScanMode::Fast, false);
    report.targets.swap(1, 2);
    let mut ctrl =
        MenuController::new(LoadedConfig::Graphical(BootConfig::default()), report, true);
    assert!(ctrl.focus_retry(failed));
    assert_eq!(ctrl.countdown_secs(), None);
    ctrl.handle_input(MenuInputEvent::ToggleBootNext);
    assert!(
        matches!(ctrl.handle_input(MenuInputEvent::Confirm),MenuAction::BootTarget{target,use_bootnext:true} if target.id==failed)
    );
    assert!(!ctrl.focus_retry("disconnected"));
    ctrl.handle_input(MenuInputEvent::ToggleBootNext);
    assert!(!matches!(
        ctrl.handle_input(MenuInputEvent::Confirm),
        MenuAction::BootTarget { .. }
    ));
    ctrl.handle_input(MenuInputEvent::MoveDown);
    assert!(matches!(
        ctrl.handle_input(MenuInputEvent::Confirm),
        MenuAction::BootTarget { .. }
    ));
}
#[test]
fn review_ascii_tap_selects_its_visible_row() {
    let ctrl = MenuController::new(
        LoadedConfig::EmergencyAscii {
            reason: "file missing".into(),
        },
        sample_report(ScanMode::Fast, false),
        true,
    );
    // First row y=152..216, second row y=228..292.
    assert_eq!(ctrl.touch_index(1280, 800, 150, 250), Some(1));
    assert_eq!(ctrl.touch_index(1280, 800, 150, 220), None);
    assert_eq!(ctrl.touch_index(1280, 800, 10, 250), None);
    // The first visible row changes when the final item scrolls into view.
    let mut report = sample_report(ScanMode::Fast, false);
    report.targets = report.targets.iter().cycle().take(10).cloned().collect();
    let mut scrolled = MenuController::new(
        LoadedConfig::EmergencyAscii {
            reason: "missing".into(),
        },
        report,
        true,
    );
    scrolled.handle_input(MenuInputEvent::MoveUp);
    assert_eq!(scrolled.touch_index(1280, 800, 150, 160), Some(3));
}

#[test]
fn display_failure_cancels_countdown_and_removes_the_stale_countdown_message() {
    let mut ctrl = MenuController::new(
        LoadedConfig::Graphical(BootConfig::default()),
        sample_report(ScanMode::Fast, false),
        true,
    );
    ctrl.degrade_to_ascii("GOP output failed");
    assert_eq!(ctrl.countdown_secs(), None);
    assert_eq!(ctrl.tick_countdown_second(), MenuAction::None);
    let text = render_ascii_emergency_text(&ctrl.build_ascii_view("0.1.0")).join("\n");
    assert!(text.contains("GOP output failed"));
    assert!(!text.contains("Auto-booting"));
}

#[test]
fn recheck_retry_unplugged_during_deep_scan() {
    let mut ctrl = MenuController::new(
        LoadedConfig::Graphical(BootConfig::default()),
        sample_report(ScanMode::Fast, true),
        true,
    );
    assert!(ctrl.focus_retry(r"usb:\EFI\BOOT\BOOTX64.EFI"));
    assert_eq!(
        ctrl.handle_input(MenuInputEvent::DeepScan),
        MenuAction::RequestDeepScan
    );
    ctrl.apply_discovery_report(sample_report(ScanMode::Deep, false));
    let _ = ctrl.handle_input(MenuInputEvent::ToggleBootNext);
    let result = ctrl.handle_input(MenuInputEvent::Confirm);
    if let MenuAction::BootTarget {
        target,
        use_bootnext,
    } = result
    {
        panic!(
            "Started a different target {} via BootNext={use_bootnext}",
            target.id
        );
    }
    assert!(
        ctrl.banner()
            .unwrap()
            .text
            .contains("select another system")
    );
    ctrl.handle_input(MenuInputEvent::MoveUp);
    assert!(
        ctrl.banner()
            .is_none_or(|b| !b.text.contains("select another system"))
    );
    assert!(matches!(
        ctrl.handle_input(MenuInputEvent::Confirm),
        MenuAction::BootTarget {
            use_bootnext: false,
            ..
        }
    ));
}
