use uefi_probe::orientation::{
    CORNER_BL_BLUE, CORNER_BR_YELLOW, CORNER_TL_RED, CORNER_TR_GREEN, GopPixelFormat, Rgb,
    Rotation, encode_pixel, verify_corner_markers,
};
use uefi_probe::pattern::{BG_COLOR, corner_sample_points, render_orientation_pattern};

#[test]
fn maps_logical_corners_to_raw_coordinates_for_all_four_rotations() {
    let raw_w = 800;
    let raw_h = 1280;

    assert_eq!(Rotation::Deg0.logical_dimensions(raw_w, raw_h), (800, 1280));
    assert_eq!(
        Rotation::Deg0.map_logical_to_raw(0, 0, raw_w, raw_h),
        Some((0, 0))
    );
    assert_eq!(
        Rotation::Deg0.map_logical_to_raw(799, 1279, raw_w, raw_h),
        Some((799, 1279))
    );
    assert_eq!(
        Rotation::Deg0.map_logical_to_raw(800, 0, raw_w, raw_h),
        None
    );

    // 90° CW: logical (1280x800) maps TL -> raw TR (799, 0), TR -> raw BR (799, 1279)
    assert_eq!(
        Rotation::Deg90Cw.logical_dimensions(raw_w, raw_h),
        (1280, 800)
    );
    assert_eq!(
        Rotation::Deg90Cw.map_logical_to_raw(0, 0, raw_w, raw_h),
        Some((799, 0))
    );
    assert_eq!(
        Rotation::Deg90Cw.map_logical_to_raw(1279, 0, raw_w, raw_h),
        Some((799, 1279))
    );
    assert_eq!(
        Rotation::Deg90Cw.map_logical_to_raw(0, 799, raw_w, raw_h),
        Some((0, 0))
    );
    assert_eq!(
        Rotation::Deg90Cw.map_logical_to_raw(1279, 799, raw_w, raw_h),
        Some((0, 1279))
    );

    // 180°: logical (800x1280) maps TL -> raw BR (799, 1279)
    assert_eq!(
        Rotation::Deg180.logical_dimensions(raw_w, raw_h),
        (800, 1280)
    );
    assert_eq!(
        Rotation::Deg180.map_logical_to_raw(0, 0, raw_w, raw_h),
        Some((799, 1279))
    );
    assert_eq!(
        Rotation::Deg180.map_logical_to_raw(799, 0, raw_w, raw_h),
        Some((0, 1279))
    );

    // 270° CW (90° CCW): logical (1280x800) maps TL -> raw BL (0, 1279), TR -> raw TL (0, 0)
    assert_eq!(
        Rotation::Deg270Cw.logical_dimensions(raw_w, raw_h),
        (1280, 800)
    );
    assert_eq!(
        Rotation::Deg270Cw.map_logical_to_raw(0, 0, raw_w, raw_h),
        Some((0, 1279))
    );
    assert_eq!(
        Rotation::Deg270Cw.map_logical_to_raw(1279, 0, raw_w, raw_h),
        Some((0, 0))
    );
    assert_eq!(
        Rotation::Deg270Cw.map_logical_to_raw(0, 799, raw_w, raw_h),
        Some((799, 1279))
    );
    assert_eq!(
        Rotation::Deg270Cw.map_logical_to_raw(1279, 799, raw_w, raw_h),
        Some((799, 0))
    );
    assert_eq!(
        Rotation::Deg270Cw.map_logical_to_raw(1280, 0, raw_w, raw_h),
        None
    );
}

#[test]
fn encodes_rgb_bgr_bitmask_and_rejects_blt_only() {
    let color = Rgb::new(0x12, 0x34, 0x56);

    // UEFI PixelRedGreenBlueReserved8BitPerColor: bytes [R, G, B, 0] -> LE u32 0x0056_3412
    assert_eq!(encode_pixel(color, GopPixelFormat::Rgb), Some(0x0056_3412));
    // UEFI PixelBlueGreenRedReserved8BitPerColor: bytes [B, G, R, 0] -> LE u32 0x0012_3456
    assert_eq!(encode_pixel(color, GopPixelFormat::Bgr), Some(0x0012_3456));

    // Custom 32-bit bitmask (R=bits 16..23, G=bits 8..15, B=bits 0..7)
    let bgr_mask = GopPixelFormat::Bitmask {
        red: 0x00FF_0000,
        green: 0x0000_FF00,
        blue: 0x0000_00FF,
        reserved: 0xFF00_0000,
    };
    assert_eq!(encode_pixel(color, bgr_mask), Some(0x0012_3456));

    // Custom 16-bit-style RGB565 bitmask packed into u32
    let rgb565 = GopPixelFormat::Bitmask {
        red: 0x0000_F800,
        green: 0x0000_07E0,
        blue: 0x0000_001F,
        reserved: 0,
    };
    assert_eq!(
        encode_pixel(Rgb::new(0xFF, 0x00, 0xFF), rgb565),
        Some(0x0000_F81F)
    );

    assert_eq!(encode_pixel(color, GopPixelFormat::BltOnly), None);
}

#[test]
fn renders_distinct_color_coded_corners_and_four_orientation_cues_across_aspect_ratios() {
    let info = vec![
        String::from("DeckBoot v0.1.0 [uefi-probe]"),
        String::from("SMBIOS: Valve / Galileo"),
    ];
    let events = vec![String::from("[KEY] UP (0x0001)")];

    for (w, h) in [(800usize, 600usize), (800, 1280), (320, 240)] {
        let canvas = render_orientation_pattern(w, h, &info, &events);
        assert_eq!(canvas.width(), w);
        assert_eq!(canvas.height(), h);

        let pts = corner_sample_points(w, h);
        let tl_rgb = canvas
            .pixel_at(pts.tl.0, pts.tl.1)
            .expect("TL pixel in bounds");
        let tr_rgb = canvas
            .pixel_at(pts.tr.0, pts.tr.1)
            .expect("TR pixel in bounds");
        let bl_rgb = canvas
            .pixel_at(pts.bl.0, pts.bl.1)
            .expect("BL pixel in bounds");
        let br_rgb = canvas
            .pixel_at(pts.br.0, pts.br.1)
            .expect("BR pixel in bounds");

        assert_eq!(tl_rgb, CORNER_TL_RED, "TL red on {w}x{h}");
        assert_eq!(tr_rgb, CORNER_TR_GREEN, "TR green on {w}x{h}");
        assert_eq!(bl_rgb, CORNER_BL_BLUE, "BL blue on {w}x{h}");
        assert_eq!(br_rgb, CORNER_BR_YELLOW, "BR yellow on {w}x{h}");
        assert!(verify_corner_markers(tl_rgb, tr_rgb, bl_rgb, br_rgb));

        // Verify non-background pixels appear in each of the 4 edge orientation banner strips
        // (top middle, bottom middle, left middle, right middle).
        let top_band_has_ink = (w / 3..2 * w / 3)
            .any(|x| (4..48.min(h)).any(|y| canvas.pixel_at(x, y) != Some(BG_COLOR)));
        let bottom_band_has_ink = (w / 3..2 * w / 3).any(|x| {
            (h.saturating_sub(48)..h.saturating_sub(4))
                .any(|y| canvas.pixel_at(x, y) != Some(BG_COLOR))
        });
        let left_band_has_ink = (h / 3..2 * h / 3)
            .any(|y| (4..48.min(w)).any(|x| canvas.pixel_at(x, y) != Some(BG_COLOR)));
        let right_band_has_ink = (h / 3..2 * h / 3).any(|y| {
            (w.saturating_sub(48)..w.saturating_sub(4))
                .any(|x| canvas.pixel_at(x, y) != Some(BG_COLOR))
        });

        assert!(top_band_has_ink, "top 0-deg cue missing on {w}x{h}");
        assert!(bottom_band_has_ink, "bottom 180-deg cue missing on {w}x{h}");
        assert!(left_band_has_ink, "left 270-deg cue missing on {w}x{h}");
        assert!(right_band_has_ink, "right 90-deg cue missing on {w}x{h}");
    }
}
