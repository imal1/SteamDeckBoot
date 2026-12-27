#![cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]

use std::collections::BTreeSet;

use boot_render::{
    BootMenuScene, DEFAULT_HEIGHT, DEFAULT_WIDTH, FrameSurface, RenderBackend, RenderError,
    render_scene, render_selection_change,
};

fn assert_full_render_contract(backend: RenderBackend) {
    let scene = BootMenuScene::milestone0_benchmark();
    let mut surface =
        FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT).expect("1280x800 surface allocates");

    render_scene(backend, &scene, &mut surface).expect("full-frame render should succeed");

    // Every pixel must be fully opaque premultiplied RGBA8888 (a == 255).
    assert!(
        surface
            .pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[3] == 255),
        "{}: boot menu framebuffer must be fully opaque",
        backend.name()
    );

    // Background gradient must transition across the 1280x800 canvas.
    let top_left = surface.pixel_at(4, 4).unwrap();
    let bottom_right = surface.pixel_at(1275, 795).unwrap();
    assert_ne!(
        top_left,
        bottom_right,
        "{}: gradient background must vary from top-left to bottom-right",
        backend.name()
    );

    // Selected card (index 0) and unselected card (index 1) must be visually distinct.
    let card0 = scene.card_dirty_rect(0).unwrap();
    let card1 = scene.card_dirty_rect(1).unwrap();
    let sel_px = surface
        .pixel_at(card0.x + 24, card0.y + card0.height / 2)
        .unwrap();
    let unsel_px = surface
        .pixel_at(card1.x + 24, card1.y + card1.height / 2)
        .unwrap();
    assert_ne!(
        sel_px,
        unsel_px,
        "{}: selected card highlight/accent must differ from unselected card",
        backend.name()
    );

    // Rounded card corner neighborhood must contain multiple distinct anti-aliased shades.
    let mut unique_corner_colors = BTreeSet::new();
    for dy in 0..24 {
        for dx in 0..24 {
            let px = surface.pixel_at(card0.x + dx, card0.y + dy).unwrap();
            unique_corner_colors.insert((px.r, px.g, px.b));
        }
    }
    assert!(
        unique_corner_colors.len() >= 8,
        "{}: expected anti-aliased rounded corner transition, got only {} colors",
        backend.name(),
        unique_corner_colors.len()
    );

    // Determinism: a second render produces an identical SHA-256 digest.
    let mut second =
        FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT).expect("1280x800 surface allocates");
    render_scene(backend, &scene, &mut second).expect("second render should succeed");
    assert_eq!(surface.sha256(), second.sha256());
}

fn assert_partial_redraw_contract(backend: RenderBackend) {
    let initial = BootMenuScene::milestone0_benchmark();
    let mut next = initial.clone();
    next.selected_index = 2;

    let mut partial_surface =
        FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT).expect("1280x800 surface allocates");
    render_scene(backend, &initial, &mut partial_surface).expect("initial render should succeed");

    let dirty_rects = render_selection_change(backend, &next, 0, &mut partial_surface)
        .expect("partial selection redraw should succeed");
    assert_eq!(
        dirty_rects.len(),
        2,
        "{}: changing selection 0 -> 2 should redraw exactly 2 card dirty rects",
        backend.name()
    );
    let dirty_area: u64 = dirty_rects
        .iter()
        .map(|r| u64::from(r.width) * u64::from(r.height))
        .sum();
    assert!(
        dirty_area < u64::from(DEFAULT_WIDTH) * u64::from(DEFAULT_HEIGHT) / 2,
        "{}: partial redraw area ({dirty_area}) should be strictly less than half the screen",
        backend.name()
    );

    let mut full_surface =
        FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT).expect("1280x800 surface allocates");
    render_scene(backend, &next, &mut full_surface)
        .expect("full render of next state should succeed");

    if partial_surface.pixels() != full_surface.pixels() {
        let mut diff_count = 0usize;
        let mut max_diff = 0u8;
        let mut first_diff = None;
        for y in 0..DEFAULT_HEIGHT {
            for x in 0..DEFAULT_WIDTH {
                let a = partial_surface.pixel_at(x, y).unwrap();
                let b = full_surface.pixel_at(x, y).unwrap();
                if a != b {
                    diff_count += 1;
                    let d =
                        a.r.abs_diff(b.r)
                            .max(a.g.abs_diff(b.g))
                            .max(a.b.abs_diff(b.b))
                            .max(a.a.abs_diff(b.a));
                    max_diff = max_diff.max(d);
                    if first_diff.is_none() {
                        first_diff = Some((x, y, a, b));
                    }
                }
            }
        }
        panic!(
            "{}: partial selection redraw differed from full render: {diff_count} pixels, max_diff={max_diff}, first={first_diff:?}",
            backend.name()
        );
    }
    assert_eq!(
        partial_surface.sha256(),
        full_surface.sha256(),
        "{}: partial selection redraw must match full-frame render byte-for-byte",
        backend.name()
    );
}

fn assert_validation_contract(backend: RenderBackend) {
    let scene = BootMenuScene::milestone0_benchmark();
    let mut wrong_size = FrameSurface::try_new(640, 480).unwrap();
    assert_eq!(
        render_scene(backend, &scene, &mut wrong_size),
        Err(RenderError::SurfaceSizeMismatch)
    );

    let mut bad_scene = scene.clone();
    bad_scene.selected_index = 99;
    let mut surface = FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT).unwrap();
    assert_eq!(
        render_scene(backend, &bad_scene, &mut surface),
        Err(RenderError::SelectedIndexOutOfBounds)
    );
}

#[cfg(feature = "backend-tiny-skia")]
#[test]
fn locked_default_backend_is_tiny_skia_and_matches_explicit_backend_calls() {
    assert_eq!(boot_render::LOCKED_BACKEND, RenderBackend::TinySkia);
    assert_eq!(boot_render::LOCKED_BACKEND.name(), "tiny-skia");

    let initial = BootMenuScene::milestone0_benchmark();
    let mut next = initial.clone();
    next.selected_index = 1;

    let mut default_surface = FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT).unwrap();
    boot_render::render_boot_menu(&initial, &mut default_surface)
        .expect("default backend full render should succeed");
    let dirty = boot_render::render_boot_menu_selection_change(&next, 0, &mut default_surface)
        .expect("default backend partial selection redraw should succeed");
    assert_eq!(dirty.len(), 2);

    let mut explicit_surface = FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT).unwrap();
    render_scene(RenderBackend::TinySkia, &next, &mut explicit_surface).unwrap();
    assert_eq!(default_surface.sha256(), explicit_surface.sha256());
}

#[cfg(feature = "backend-tiny-skia")]
#[test]
fn tiny_skia_satisfies_full_partial_and_validation_contracts() {
    assert_full_render_contract(RenderBackend::TinySkia);
    assert_partial_redraw_contract(RenderBackend::TinySkia);
    assert_validation_contract(RenderBackend::TinySkia);
}

#[cfg(feature = "backend-vello-cpu")]
#[test]
fn vello_cpu_satisfies_full_partial_and_validation_contracts() {
    assert_full_render_contract(RenderBackend::VelloCpu);
    assert_partial_redraw_contract(RenderBackend::VelloCpu);
    assert_validation_contract(RenderBackend::VelloCpu);
}

fn assert_partial_redraw_matches_full_at_resolutions(backend: RenderBackend) {
    let base_targets = BootMenuScene::milestone0_benchmark().targets;
    for (width, height) in [(1280u32, 800u32), (1920, 1080), (800, 1280), (640, 480)] {
        let initial = BootMenuScene::new(width, height, base_targets.clone(), 0, Some(5));
        let mut next = initial.clone();
        next.selected_index = 1;

        // Adjacent card dirty rects must stay non-overlapping and in bounds.
        let rects: Vec<_> = (0..initial.targets.len())
            .map(|idx| {
                initial
                    .card_dirty_rect(idx)
                    .expect("card dirty rect exists")
            })
            .collect();
        for pair in rects.windows(2) {
            assert!(
                pair[0].y + pair[0].height <= pair[1].y,
                "{} {width}x{height}: card dirty rects overlapped: {:?} vs {:?}",
                backend.name(),
                pair[0],
                pair[1]
            );
        }

        let mut partial_surface =
            FrameSurface::try_new(width, height).expect("surface should allocate");
        render_scene(backend, &initial, &mut partial_surface)
            .expect("initial full render should succeed");
        render_selection_change(backend, &next, 0, &mut partial_surface)
            .expect("partial selection redraw should succeed");

        let mut full_surface =
            FrameSurface::try_new(width, height).expect("surface should allocate");
        render_scene(backend, &next, &mut full_surface)
            .expect("full render of next state should succeed");

        assert_eq!(
            partial_surface.pixels(),
            full_surface.pixels(),
            "{} {width}x{height}: partial redraw must match full render byte-for-byte",
            backend.name()
        );
    }
}

#[cfg(feature = "backend-tiny-skia")]
#[test]
fn tiny_skia_partial_redraw_matches_full_across_resolutions() {
    assert_partial_redraw_matches_full_at_resolutions(RenderBackend::TinySkia);
}

#[cfg(feature = "backend-vello-cpu")]
#[test]
fn vello_cpu_partial_redraw_matches_full_across_resolutions() {
    assert_partial_redraw_matches_full_at_resolutions(RenderBackend::VelloCpu);
}

#[cfg(all(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
#[test]
fn tiny_skia_and_vello_cpu_render_visually_equivalent_boot_menu() {
    let scene = BootMenuScene::milestone0_benchmark();
    let mut ts_surface = FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT).unwrap();
    let mut vc_surface = FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT).unwrap();

    render_scene(RenderBackend::TinySkia, &scene, &mut ts_surface).unwrap();
    render_scene(RenderBackend::VelloCpu, &scene, &mut vc_surface).unwrap();

    let total_channels = (DEFAULT_WIDTH as u64) * (DEFAULT_HEIGHT as u64) * 3;
    let sum_abs_diff: u64 = ts_surface
        .pixels()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(vc_surface.pixels().as_chunks::<4>().0.iter())
        .map(|(a, b)| {
            u64::from(a[0].abs_diff(b[0]))
                + u64::from(a[1].abs_diff(b[1]))
                + u64::from(a[2].abs_diff(b[2]))
        })
        .sum();

    let mean_abs_diff = sum_abs_diff as f64 / total_channels as f64;
    assert!(
        mean_abs_diff < 2.0,
        "both backends should render the same scene closely; mean RGB channel diff was {mean_abs_diff:.4}"
    );
}
