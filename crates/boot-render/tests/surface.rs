use boot_render::{FrameSurface, RgbaColor, rgba_to_bgrx_bytes, rgba_to_rgbx_bytes};

#[test]
fn converts_rgba_pixels_to_gop_bgrx_rgbx_and_rgb24_without_channel_swap() {
    let px = RgbaColor::new(0x11, 0x22, 0x33, 0xFF);
    assert_eq!(
        rgba_to_bgrx_bytes(px.to_rgba_bytes()),
        [0x33, 0x22, 0x11, 0x00]
    );
    assert_eq!(
        rgba_to_rgbx_bytes(px.to_rgba_bytes()),
        [0x11, 0x22, 0x33, 0x00]
    );

    let mut surface = FrameSurface::try_new(2, 1).expect("2x1 surface should allocate");
    surface.clear(px);
    assert_eq!(surface.to_rgb24(), vec![0x11, 0x22, 0x33, 0x11, 0x22, 0x33]);
}

#[test]
fn allocates_zeroed_rgba8888_surface_with_expected_byte_length() {
    let surface = FrameSurface::try_new(4, 3).expect("4x3 surface should allocate");
    assert_eq!(surface.width(), 4);
    assert_eq!(surface.height(), 3);
    assert_eq!(surface.pixels().len(), 4 * 3 * 4);
    assert_eq!(surface.pixel_at(0, 0), Some(RgbaColor::new(0, 0, 0, 0)));
    assert_eq!(surface.pixel_at(3, 2), Some(RgbaColor::new(0, 0, 0, 0)));
    assert_eq!(surface.pixel_at(4, 0), None);
    assert_eq!(surface.pixel_at(0, 3), None);
}

#[test]
fn rejects_zero_or_overflowing_surface_dimensions() {
    assert!(FrameSurface::try_new(0, 10).is_none());
    assert!(FrameSurface::try_new(10, 0).is_none());
    assert!(FrameSurface::try_new(u32::MAX, u32::MAX).is_none());
}

#[test]
fn clear_fills_every_pixel_in_rgba_byte_order() {
    let mut surface = FrameSurface::try_new(2, 2).expect("2x2 surface should allocate");
    let slate = RgbaColor::new(0x12, 0x34, 0x56, 0xFF);
    surface.clear(slate);

    assert_eq!(
        surface.pixels(),
        &[
            0x12, 0x34, 0x56, 0xFF, // (0, 0)
            0x12, 0x34, 0x56, 0xFF, // (1, 0)
            0x12, 0x34, 0x56, 0xFF, // (0, 1)
            0x12, 0x34, 0x56, 0xFF, // (1, 1)
        ]
    );
    assert_eq!(surface.pixel_at(1, 1), Some(slate));
}

#[test]
fn clear_enforces_premultiplied_rgba8888_for_translucent_and_transparent_colors() {
    let mut surface = FrameSurface::try_new(2, 1).expect("2x1 surface should allocate");

    // Translucent straight RGBA (200, 100, 50, 128) -> premultiplied (100, 50, 25, 128).
    surface.clear(RgbaColor::new(200, 100, 50, 128));
    assert_eq!(surface.pixels(), &[100, 50, 25, 128, 100, 50, 25, 128]);
    assert_eq!(
        surface.pixel_at(0, 0),
        Some(RgbaColor::new(100, 50, 25, 128))
    );

    // Fully transparent straight RGBA (255, 128, 64, 0) -> premultiplied (0, 0, 0, 0).
    surface.clear(RgbaColor::new(255, 128, 64, 0));
    assert_eq!(surface.pixels(), &[0, 0, 0, 0, 0, 0, 0, 0]);
}
