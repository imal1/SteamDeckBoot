use boot_render::{
    BootMenuScene, BootTargetItem, BootTargetKind, DEFAULT_HEIGHT, DEFAULT_WIDTH, FrameSurface,
    RgbaColor, sha256_bytes, sha256_hex,
};

#[test]
fn sha256_matches_nist_reference_vectors() {
    // Independent NIST FIPS 180-4 test vectors.
    assert_eq!(
        sha256_hex(&sha256_bytes(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(&sha256_bytes(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(&sha256_bytes(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

#[test]
fn surface_sha256_hashes_raw_rgba_pixels_deterministically() {
    let mut surface = FrameSurface::try_new(2, 2).expect("2x2 surface should allocate");
    surface.clear(RgbaColor::new(0x10, 0x20, 0x30, 0xFF));

    let expected = sha256_bytes(&[
        0x10, 0x20, 0x30, 0xFF, //
        0x10, 0x20, 0x30, 0xFF, //
        0x10, 0x20, 0x30, 0xFF, //
        0x10, 0x20, 0x30, 0xFF, //
    ]);
    assert_eq!(surface.sha256(), expected);
}

#[test]
fn milestone0_benchmark_scene_defines_1280x800_boot_targets_and_tight_dirty_rects() {
    let scene = BootMenuScene::milestone0_benchmark();
    assert_eq!(scene.width, DEFAULT_WIDTH);
    assert_eq!(scene.height, DEFAULT_HEIGHT);
    assert_eq!(scene.width, 1280);
    assert_eq!(scene.height, 800);
    assert_eq!(scene.targets.len(), 4);
    assert_eq!(scene.selected_index, 0);
    assert_eq!(scene.countdown_secs, Some(5));

    // Each target card has an in-bounds, non-empty dirty rect strictly smaller than the frame.
    let full_area = u64::from(scene.width) * u64::from(scene.height);
    let mut rects = Vec::new();
    for idx in 0..scene.targets.len() {
        let rect = scene
            .card_dirty_rect(idx)
            .expect("every card should expose a valid dirty rect");
        assert!(rect.width > 0 && rect.height > 0);
        assert!(rect.x + rect.width <= scene.width);
        assert!(rect.y + rect.height <= scene.height);
        assert!(u64::from(rect.width) * u64::from(rect.height) < full_area / 2);
        rects.push(rect);
    }

    // Out-of-bounds card index returns None.
    assert!(scene.card_dirty_rect(scene.targets.len()).is_none());

    // Cards are laid out without overlapping each other vertically.
    for pair in rects.windows(2) {
        assert!(
            pair[0].y + pair[0].height <= pair[1].y,
            "card dirty rects must not overlap: {:?} vs {:?}",
            pair[0],
            pair[1]
        );
    }
}

#[test]
fn custom_boot_target_list_exposes_distinct_kinds() {
    let targets = vec![
        BootTargetItem::new(BootTargetKind::SteamOs, "SteamOS", "NVMe · Host ESP", "SSD"),
        BootTargetItem::new(
            BootTargetKind::Windows,
            "Windows 11",
            "NVMe · BootMgr",
            "SSD",
        ),
        BootTargetItem::new(
            BootTargetKind::LinuxUki,
            "Linux UKI",
            "SD · /EFI/Linux",
            "SD",
        ),
        BootTargetItem::new(
            BootTargetKind::FirmwareSetup,
            "UEFI Firmware",
            "BIOS Setup",
            "FW",
        ),
    ];
    let scene = BootMenuScene::new(1280, 800, targets, 1, None);
    assert_eq!(scene.selected_index, 1);
    assert!(scene.countdown_secs.is_none());
    assert_eq!(scene.targets[0].kind, BootTargetKind::SteamOs);
    assert_eq!(scene.targets[3].kind, BootTargetKind::FirmwareSetup);
}
