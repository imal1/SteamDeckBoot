use boot_config::{RotationSetting, ThemeColor, ThemeConfig};
use boot_render::{
    AsciiEmergencyEntry, AsciiEmergencyMenu, BannerLevel, BootTargetKind, FrameSurface, MenuBanner,
    MenuEntryView, MenuTheme, MenuView, PanelRotation, RgbaColor, STEAM_DECK_LCD_DEFAULT_ROTATION,
    STEAM_DECK_OLED_DEFAULT_ROTATION, detect_panel_rotation, render_ascii_emergency_screen,
    render_ascii_emergency_surface, render_ascii_emergency_text, rotate_surface, sha256_hex,
};

#[cfg(feature = "backend-tiny-skia")]
use boot_render::{render_graphical_menu, render_graphical_menu_for_physical};

fn sample_entries() -> Vec<MenuEntryView> {
    vec![
        MenuEntryView {
            kind: BootTargetKind::SteamOs,
            label: String::from("SteamOS"),
            subtitle: String::from("NVMe  \\EFI\\steamos\\steamcl.efi"),
            media_badge: String::from("INT"),
            bootnext_enabled: false,
            is_default: true,
        },
        MenuEntryView {
            kind: BootTargetKind::Windows,
            label: String::from("Windows Boot Manager"),
            subtitle: String::from("NVMe  \\EFI\\Microsoft\\Boot\\bootmgfw.efi"),
            media_badge: String::from("INT"),
            bootnext_enabled: true,
            is_default: false,
        },
        MenuEntryView {
            kind: BootTargetKind::LinuxUki,
            label: String::from("Arch Linux"),
            subtitle: String::from("SD  \\EFI\\Linux\\arch-linux.efi"),
            media_badge: String::from("SD"),
            bootnext_enabled: false,
            is_default: false,
        },
    ]
}

fn sample_menu_view() -> MenuView {
    MenuView {
        title: String::from("DeckBoot"),
        subtitle: String::from("Steam Deck UEFI Boot Manager"),
        version: String::from("0.1.0"),
        entries: sample_entries(),
        selected_index: 0,
        countdown_secs: Some(5),
        banner: Some(MenuBanner {
            level: BannerLevel::Info,
            text: String::from("Fast scan complete: 3 Boot Targets"),
        }),
        status_hint: Some(String::from("Panel: 800x1280 (90 deg CW)")),
        action_bar: String::from(boot_render::DEFAULT_ACTION_BAR),
        theme: MenuTheme::from_config(&ThemeConfig::default()),
    }
}

#[test]
fn four_way_panel_rotation_maps_corners_bijectively() {
    let mut logical = FrameSurface::try_new(4, 2).unwrap();
    let tl = RgbaColor::new(0xE5, 0x39, 0x35, 0xFF);
    let tr = RgbaColor::new(0x43, 0xA0, 0x47, 0xFF);
    let bl = RgbaColor::new(0x1E, 0x88, 0xE5, 0xFF);
    let br = RgbaColor::new(0xFD, 0xD8, 0x35, 0xFF);

    let set_px = |surf: &mut FrameSurface, x: u32, y: u32, c: RgbaColor| {
        let idx = ((y * surf.width() + x) * 4) as usize;
        surf.pixels_mut()[idx..idx + 4].copy_from_slice(&c.to_rgba_bytes());
    };
    set_px(&mut logical, 0, 0, tl);
    set_px(&mut logical, 3, 0, tr);
    set_px(&mut logical, 0, 1, bl);
    set_px(&mut logical, 3, 1, br);

    // 0 deg: unchanged
    let r0 = rotate_surface(&logical, PanelRotation::Deg0).unwrap();
    assert_eq!((r0.width(), r0.height()), (4, 2));
    assert_eq!(r0.pixel_at(0, 0), Some(tl));
    assert_eq!(r0.pixel_at(3, 0), Some(tr));
    assert_eq!(r0.pixel_at(0, 1), Some(bl));
    assert_eq!(r0.pixel_at(3, 1), Some(br));

    // 90 deg CW: logical (4x2) -> physical (2x4); TL(0,0)->(1,0), TR(3,0)->(1,3), BL(0,1)->(0,0), BR(3,1)->(0,3)
    let r90 = rotate_surface(&logical, PanelRotation::Deg90Cw).unwrap();
    assert_eq!((r90.width(), r90.height()), (2, 4));
    assert_eq!(r90.pixel_at(1, 0), Some(tl));
    assert_eq!(r90.pixel_at(1, 3), Some(tr));
    assert_eq!(r90.pixel_at(0, 0), Some(bl));
    assert_eq!(r90.pixel_at(0, 3), Some(br));

    // 180 deg: logical (4x2) -> physical (4x2); TL->BR, TR->BL, BL->TR, BR->TL
    let r180 = rotate_surface(&logical, PanelRotation::Deg180).unwrap();
    assert_eq!((r180.width(), r180.height()), (4, 2));
    assert_eq!(r180.pixel_at(3, 1), Some(tl));
    assert_eq!(r180.pixel_at(0, 1), Some(tr));
    assert_eq!(r180.pixel_at(3, 0), Some(bl));
    assert_eq!(r180.pixel_at(0, 0), Some(br));

    // 270 deg CW: logical (4x2) -> physical (2x4); TL(0,0)->(0,3), TR(3,0)->(0,0), BL(0,1)->(1,3), BR(3,1)->(1,0)
    let r270 = rotate_surface(&logical, PanelRotation::Deg270Cw).unwrap();
    assert_eq!((r270.width(), r270.height()), (2, 4));
    assert_eq!(r270.pixel_at(0, 3), Some(tl));
    assert_eq!(r270.pixel_at(0, 0), Some(tr));
    assert_eq!(r270.pixel_at(1, 3), Some(bl));
    assert_eq!(r270.pixel_at(1, 0), Some(br));

    // Verify inverse mapping across every coordinate for all 4 rotations.
    for rot in [
        PanelRotation::Deg0,
        PanelRotation::Deg90Cw,
        PanelRotation::Deg180,
        PanelRotation::Deg270Cw,
    ] {
        let (pw, ph) = rot.physical_dimensions(4, 2);
        assert_eq!(rot.logical_dimensions(pw, ph), (4, 2));
        for ly in 0..2 {
            for lx in 0..4 {
                let (px, py) = rot.map_logical_to_physical(lx, ly, pw, ph).unwrap();
                assert_eq!(rot.map_physical_to_logical(px, py, pw, ph), Some((lx, ly)));
            }
        }
    }
}

#[test]
fn detects_steam_deck_portrait_external_landscape_and_manual_overrides() {
    assert_eq!(
        detect_panel_rotation(Some("Jupiter"), 800, 1280, RotationSetting::Auto),
        STEAM_DECK_LCD_DEFAULT_ROTATION
    );
    assert_eq!(
        detect_panel_rotation(Some("Galileo"), 800, 1280, RotationSetting::Auto),
        STEAM_DECK_OLED_DEFAULT_ROTATION
    );
    assert_eq!(
        detect_panel_rotation(Some("Galileo"), 1920, 1080, RotationSetting::Auto),
        PanelRotation::Deg0
    );
    assert_eq!(
        detect_panel_rotation(Some("QEMU Standard PC"), 1280, 800, RotationSetting::Auto),
        PanelRotation::Deg0
    );
    assert_eq!(
        detect_panel_rotation(Some("Galileo"), 800, 1280, RotationSetting::Deg270),
        PanelRotation::Deg270Cw
    );
    assert_eq!(
        detect_panel_rotation(Some("Galileo"), 800, 1280, RotationSetting::Deg0),
        PanelRotation::Deg0
    );
    assert_eq!(
        detect_panel_rotation(None, 1920, 1080, RotationSetting::Deg180),
        PanelRotation::Deg180
    );
}

#[cfg(feature = "backend-tiny-skia")]
#[test]
fn snapshot_800x1280_steam_deck_vertical_rotated_panel() {
    let rotation = detect_panel_rotation(Some("Galileo"), 800, 1280, RotationSetting::Auto);
    assert_eq!(rotation.logical_dimensions(800, 1280), (1280, 800));

    let view = sample_menu_view();
    let physical = render_graphical_menu_for_physical(&view, 800, 1280, rotation)
        .expect("800x1280 rotated graphical render should succeed");
    assert_eq!((physical.width(), physical.height()), (800, 1280));
    assert!(
        physical
            .pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[3] == 255),
        "physical 800x1280 framebuffer must be fully opaque"
    );

    // Exact orientation invariant: physical output must match logical 1280x800 rotated by `rotation`.
    let mut logical = FrameSurface::try_new(1280, 800).unwrap();
    render_graphical_menu(&view, &mut logical).unwrap();
    let expected_physical = rotate_surface(&logical, rotation).unwrap();
    assert_eq!(physical.sha256(), expected_physical.sha256());

    // Verify logical corners land on the exact rotated physical corners (non-trivial gradient).
    let logical_tl = logical.pixel_at(4, 4).unwrap();
    let logical_br = logical.pixel_at(1275, 795).unwrap();
    assert_ne!(logical_tl, logical_br);
    let (ptl_x, ptl_y) = rotation.map_logical_to_physical(4, 4, 800, 1280).unwrap();
    let (pbr_x, pbr_y) = rotation
        .map_logical_to_physical(1275, 795, 800, 1280)
        .unwrap();
    assert_eq!(physical.pixel_at(ptl_x, ptl_y), Some(logical_tl));
    assert_eq!(physical.pixel_at(pbr_x, pbr_y), Some(logical_br));

    assert_eq!(
        sha256_hex(&physical.sha256()),
        "bcc2988ed3d2cf88f35d03e27034e7995a280e3548fdce2bc6b221b75410f0f4"
    );
    // Determinism across invocations.
    let second = render_graphical_menu_for_physical(&view, 800, 1280, rotation).unwrap();
    assert_eq!(sha256_hex(&physical.sha256()), sha256_hex(&second.sha256()));

    // Changing selection or theme accent visibly changes the rotated frame.
    let mut moved = view.clone();
    moved.selected_index = 1;
    let moved_phys = render_graphical_menu_for_physical(&moved, 800, 1280, rotation).unwrap();
    assert_ne!(physical.sha256(), moved_phys.sha256());

    let mut custom_theme = view;
    custom_theme.theme = MenuTheme::from_config(&ThemeConfig {
        accent: ThemeColor::new(0xFF, 0x80, 0x20),
        ..ThemeConfig::default()
    });
    let themed_phys =
        render_graphical_menu_for_physical(&custom_theme, 800, 1280, rotation).unwrap();
    assert_ne!(physical.sha256(), themed_phys.sha256());
}

#[cfg(feature = "backend-tiny-skia")]
#[test]
fn snapshot_1920x1080_external_landscape_monitor() {
    let rotation = detect_panel_rotation(Some("Galileo"), 1920, 1080, RotationSetting::Auto);
    assert_eq!(rotation, PanelRotation::Deg0);

    let mut view = sample_menu_view();
    view.status_hint = Some(String::from("Panel: 1920x1080 (0 deg)"));
    view.banner = Some(MenuBanner {
        level: BannerLevel::Warning,
        text: String::from("BootNext enabled for Windows Boot Manager"),
    });

    let physical = render_graphical_menu_for_physical(&view, 1920, 1080, rotation)
        .expect("1920x1080 landscape render should succeed");
    assert_eq!((physical.width(), physical.height()), (1920, 1080));
    assert!(
        physical
            .pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[3] == 255)
    );

    // Direct 0-degree orientation: top-left differs from bottom-right and matches unrotated logical render.
    let mut direct = FrameSurface::try_new(1920, 1080).unwrap();
    render_graphical_menu(&view, &mut direct).unwrap();
    assert_eq!(physical.sha256(), direct.sha256());
    assert_ne!(physical.pixel_at(8, 8), physical.pixel_at(1910, 1070));

    assert_eq!(
        sha256_hex(&physical.sha256()),
        "4e52ebe0050d7537506d3ea77f60594c86ff4c2150a2bf05ff665213cb956ff2"
    );
    // Toggle BootNext off on entry #1 must visibly change the framebuffer.
    let mut no_bootnext = view.clone();
    no_bootnext.entries[1].bootnext_enabled = false;
    let updated = render_graphical_menu_for_physical(&no_bootnext, 1920, 1080, rotation).unwrap();
    assert_ne!(physical.sha256(), updated.sha256());
}

#[test]
fn snapshot_ascii_emergency_fallback_renders_text_and_rotated_framebuffer_without_external_assets()
{
    let menu = AsciiEmergencyMenu {
        version: String::from("0.1.0"),
        fallback_reason: String::from("Config TOML syntax error at line 4: expected '=' after key"),
        entries: vec![
            AsciiEmergencyEntry {
                label: String::from("SteamOS"),
                media_tag: String::from("INT"),
                file_path: String::from("\\EFI\\steamos\\steamcl.efi"),
                bootnext_enabled: false,
            },
            AsciiEmergencyEntry {
                label: String::from("Windows Boot Manager"),
                media_tag: String::from("INT"),
                file_path: String::from("\\EFI\\Microsoft\\Boot\\bootmgfw.efi"),
                bootnext_enabled: true,
            },
        ],
        selected_index: 0,
        status_line: Some(String::from("2 targets discovered (Fast scan)")),
    };

    // 1. Pure text-console representation for ConOut / serial fallback.
    let lines = render_ascii_emergency_text(&menu);
    let joined = lines.join("\n");
    assert!(joined.contains("ASCII EMERGENCY FALLBACK"));
    assert!(joined.contains("Config TOML syntax error at line 4"));
    assert!(joined.contains("> [1] SteamOS"));
    assert!(joined.contains("[2] Windows Boot Manager"));
    assert!(joined.contains("[BootNext]"));
    assert!(joined.contains("[Enter] Boot"));
    assert!(joined.contains("[R] Deep Scan"));
    assert!(joined.contains("[F2] BIOS"));

    // 2. Zero-dep bitmap framebuffer fallback (landscape + rotated 800x1280 Steam Deck).
    let landscape = render_ascii_emergency_surface(&menu, 1280, 800)
        .expect("ASCII emergency landscape surface must render");
    assert_eq!((landscape.width(), landscape.height()), (1280, 800));
    assert!(
        landscape
            .pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[3] == 255)
    );

    let rotated = render_ascii_emergency_screen(&menu, 800, 1280, STEAM_DECK_OLED_DEFAULT_ROTATION)
        .expect("ASCII emergency rotated 800x1280 screen must render");
    assert_eq!((rotated.width(), rotated.height()), (800, 1280));
    let expected_rotated = rotate_surface(&landscape, STEAM_DECK_OLED_DEFAULT_ROTATION).unwrap();
    assert_eq!(rotated.sha256(), expected_rotated.sha256());

    // Selection change visibly updates both text and framebuffer deterministically.
    let mut moved = menu.clone();
    moved.selected_index = 1;
    let moved_lines = render_ascii_emergency_text(&moved).join("\n");
    assert!(moved_lines.contains("> [2] Windows Boot Manager"));
    let moved_surface = render_ascii_emergency_surface(&moved, 1280, 800).unwrap();
    assert_ne!(landscape.sha256(), moved_surface.sha256());

    assert_eq!(
        sha256_hex(&landscape.sha256()),
        "49bd30f4dc0c753eac15b737879b58ed11818c8631154365a0e27e52e1965378"
    );
    // Deterministic repeat render.
    let repeat = render_ascii_emergency_surface(&menu, 1280, 800).unwrap();
    assert_eq!(landscape.sha256(), repeat.sha256());

    // Empty discovery list must never panic and must still guide deep scan.
    let empty = AsciiEmergencyMenu {
        version: String::from("0.1.0"),
        fallback_reason: String::from("Config missing: \\EFI\\deckboot\\deckboot.toml"),
        entries: Vec::new(),
        selected_index: 0,
        status_line: None,
    };
    let empty_text = render_ascii_emergency_text(&empty).join("\n");
    assert!(empty_text.contains("No Boot Targets"));
    assert!(render_ascii_emergency_surface(&empty, 800, 600).is_some());
}

#[cfg(feature = "backend-tiny-skia")]
#[test]
fn bios_action_and_unconfirmed_boot_reason_are_visible_at_800p() {
    let mut view = sample_menu_view();
    view.action_bar = boot_render::DEFAULT_ACTION_BAR.into();
    view.banner = Some(MenuBanner {
        level: BannerLevel::Warning,
        text: "Auto-boot paused: SteamOS did not confirm last boot".into(),
    });
    let render = |v: &MenuView| {
        render_graphical_menu_for_physical(v, 1280, 800, PanelRotation::Deg0).unwrap()
    };
    let expected = render(&view);
    let mut missing = view.clone();
    missing.action_bar = missing.action_bar.replace("[F2] BIOS", "         ");
    assert!(
        expected.pixels() != render(&missing).pixels(),
        "BIOS hint was clipped"
    );
    view.banner.as_mut().unwrap().text.pop();
    view.banner.as_mut().unwrap().text.push(' ');
    assert!(
        expected.pixels() != render(&view).pixels(),
        "last word of reason was clipped"
    );
}
