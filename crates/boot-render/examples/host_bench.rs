#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
use std::env;
#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
use std::fs;
#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
use std::io::Write;
use std::process;
#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
use std::time::Instant;

#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
use boot_render::{
    BootMenuScene, DEFAULT_HEIGHT, DEFAULT_WIDTH, FrameSurface, RenderBackend, render_scene,
    render_selection_change, sha256_hex,
};

#[cfg(not(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu")))]
fn main() {
    eprintln!(
        "host_bench requires at least one backend feature (backend-tiny-skia or backend-vello-cpu)"
    );
    process::exit(2);
}

#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
fn main() {
    let args: Vec<String> = env::args().collect();
    let mut backend_arg: Option<String> = None;
    let mut iterations: usize = 15;
    let mut dump_ppm: Option<String> = None;
    let mut compare_ppm: Option<String> = None;
    let mut compare_backends = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--backend" => {
                i += 1;
                backend_arg = args.get(i).cloned();
            }
            "--iterations" => {
                i += 1;
                iterations = args
                    .get(i)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(15)
                    .max(1);
            }
            "--dump-ppm" => {
                i += 1;
                dump_ppm = args.get(i).cloned();
            }
            "--compare-ppm" => {
                i += 1;
                compare_ppm = args.get(i).cloned();
            }
            "--compare-backends" => {
                compare_backends = true;
            }
            other => {
                eprintln!("unknown argument: {other}");
                process::exit(2);
            }
        }
        i += 1;
    }

    if compare_backends {
        run_cross_backend_comparison();
        return;
    }

    let backend = parse_backend(backend_arg.as_deref());
    let scene = BootMenuScene::milestone0_benchmark();
    let mut surface =
        FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT).expect("1280x800 surface allocates");

    // 1. Cold first-frame render
    let t0 = Instant::now();
    render_scene(backend, &scene, &mut surface).expect("first-frame render failed");
    let first_frame_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let full_sha256 = sha256_hex(&surface.sha256());

    if let Some(ppm_path) = dump_ppm.as_deref() {
        write_ppm(ppm_path, &surface).expect("failed to write host PPM");
    }

    if let Some(ppm_path) = compare_ppm.as_deref() {
        compare_with_ppm(ppm_path, &surface);
    }

    // 2. Warm full-frame renders
    let mut full_times_ms = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        render_scene(backend, &scene, &mut surface).expect("warm full render failed");
        full_times_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }

    // 3. Interactive partial selection-change renders (0 -> 1 -> 2 -> 3 -> 0 ...)
    let mut partial_times_ms = Vec::with_capacity(iterations);
    let mut cur_scene = scene.clone();
    let mut after_select1_sha256 = String::new();
    let mut partial_matches_full = true;

    for step in 0..iterations {
        let prev = cur_scene.selected_index;
        let next = (prev + 1) % cur_scene.targets.len();
        cur_scene.selected_index = next;

        let start = Instant::now();
        let _dirty = render_selection_change(backend, &cur_scene, prev, &mut surface)
            .expect("partial redraw failed");
        partial_times_ms.push(start.elapsed().as_secs_f64() * 1000.0);

        if step == 0 {
            after_select1_sha256 = sha256_hex(&surface.sha256());
            let mut full_check =
                FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT).expect("surface allocates");
            render_scene(backend, &cur_scene, &mut full_check).expect("full check render failed");
            if surface.pixels() != full_check.pixels() {
                partial_matches_full = false;
            }
        }
    }

    let warm_median = median_ms(&mut full_times_ms);
    let warm_min = full_times_ms[0];
    let partial_median = median_ms(&mut partial_times_ms);
    let partial_min = partial_times_ms[0];

    println!(
        "HOST_BENCH backend={} width={} height={} iterations={} first_frame_ms={:.3} warm_full_median_ms={:.3} warm_full_min_ms={:.3} partial_median_ms={:.3} partial_min_ms={:.3} full_sha256={} select1_sha256={} partial_matches_full={}",
        backend.name(),
        DEFAULT_WIDTH,
        DEFAULT_HEIGHT,
        iterations,
        first_frame_ms,
        warm_median,
        warm_min,
        partial_median,
        partial_min,
        full_sha256,
        after_select1_sha256,
        partial_matches_full
    );

    if !partial_matches_full {
        eprintln!("ERROR: partial selection redraw did not match full-frame render!");
        process::exit(1);
    }
}

#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
fn parse_backend(name: Option<&str>) -> RenderBackend {
    match name {
        #[cfg(feature = "backend-tiny-skia")]
        Some("tiny-skia") => RenderBackend::TinySkia,
        #[cfg(feature = "backend-vello-cpu")]
        Some("vello_cpu") | Some("vello-cpu") => RenderBackend::VelloCpu,
        None => {
            #[cfg(feature = "backend-tiny-skia")]
            {
                RenderBackend::TinySkia
            }
            #[cfg(all(not(feature = "backend-tiny-skia"), feature = "backend-vello-cpu"))]
            {
                RenderBackend::VelloCpu
            }
        }
        Some(other) => {
            eprintln!("unsupported or disabled backend: {other}");
            process::exit(2);
        }
    }
}

#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
fn median_ms(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) * 0.5
    }
}

#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
fn write_ppm(path: &str, surface: &FrameSurface) -> std::io::Result<()> {
    let mut file = fs::File::create(path)?;
    write!(file, "P6\n{} {}\n255\n", surface.width(), surface.height())?;
    file.write_all(&surface.to_rgb24())?;
    Ok(())
}

#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
fn parse_ppm_p6(bytes: &[u8]) -> Result<(u32, u32, &[u8]), String> {
    let mut pos = 0usize;
    let mut tokens = Vec::with_capacity(4);
    while tokens.len() < 4 {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < bytes.len() && bytes[pos] == b'#' {
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        let start = pos;
        while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if start == pos {
            return Err("unexpected EOF in PPM header".into());
        }
        let token = std::str::from_utf8(&bytes[start..pos])
            .map_err(|e| format!("invalid UTF-8 in PPM header: {e}"))?;
        tokens.push(token);
    }
    if tokens[0] != "P6" {
        return Err(format!("expected P6 binary PPM, got {}", tokens[0]));
    }
    let width: u32 = tokens[1]
        .parse()
        .map_err(|_| format!("invalid PPM width: {}", tokens[1]))?;
    let height: u32 = tokens[2]
        .parse()
        .map_err(|_| format!("invalid PPM height: {}", tokens[2]))?;
    let maxval: u32 = tokens[3]
        .parse()
        .map_err(|_| format!("invalid PPM maxval: {}", tokens[3]))?;
    if maxval != 255 {
        return Err(format!("unsupported PPM maxval {maxval}, expected 255"));
    }
    // Single whitespace separator after maxval
    if pos >= bytes.len() || !bytes[pos].is_ascii_whitespace() {
        return Err("missing whitespace after PPM maxval".into());
    }
    pos += 1;
    let payload = &bytes[pos..];
    let expected_len = (width as usize) * (height as usize) * 3;
    if payload.len() != expected_len {
        return Err(format!(
            "PPM payload length mismatch: got {}, expected {expected_len}",
            payload.len()
        ));
    }
    Ok((width, height, payload))
}

#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
fn compare_with_ppm(path: &str, surface: &FrameSurface) {
    let raw = fs::read(path).unwrap_or_else(|e| {
        eprintln!("failed to read PPM '{path}': {e}");
        process::exit(1);
    });
    let (w, h, ppm_rgb) = parse_ppm_p6(&raw).unwrap_or_else(|e| {
        eprintln!("failed to parse PPM '{path}': {e}");
        process::exit(1);
    });
    if w != surface.width() || h != surface.height() {
        eprintln!(
            "PIXEL_COMPARE FAIL: dimension mismatch (ppm={}x{}, host={}x{})",
            w,
            h,
            surface.width(),
            surface.height()
        );
        process::exit(1);
    }

    let host_rgb = surface.to_rgb24();
    let total_pixels = (w as usize) * (h as usize);
    let mut mismatches = 0usize;
    let mut max_diff = 0u8;
    let mut first_mismatch: Option<(u32, u32, [u8; 3], [u8; 3])> = None;

    for idx in 0..total_pixels {
        let base = idx * 3;
        let a = [ppm_rgb[base], ppm_rgb[base + 1], ppm_rgb[base + 2]];
        let b = [host_rgb[base], host_rgb[base + 1], host_rgb[base + 2]];
        if a != b {
            mismatches += 1;
            let d = a[0]
                .abs_diff(b[0])
                .max(a[1].abs_diff(b[1]))
                .max(a[2].abs_diff(b[2]));
            max_diff = max_diff.max(d);
            if first_mismatch.is_none() {
                first_mismatch = Some(((idx as u32) % w, (idx as u32) / w, a, b));
            }
        }
    }

    println!(
        "PIXEL_COMPARE width={w} height={h} total_pixels={total_pixels} mismatches={mismatches} max_channel_diff={max_diff}"
    );
    if mismatches > 0 {
        eprintln!("PIXEL_COMPARE FAIL: first_mismatch={first_mismatch:?}");
        process::exit(1);
    }
}

#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
fn run_cross_backend_comparison() {
    #[cfg(not(all(feature = "backend-tiny-skia", feature = "backend-vello-cpu")))]
    {
        eprintln!("--compare-backends requires both backend-tiny-skia and backend-vello-cpu");
        process::exit(2);
    }

    #[cfg(all(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
    {
        let scene = BootMenuScene::milestone0_benchmark();
        let mut ts = FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT).unwrap();
        let mut vc = FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT).unwrap();
        render_scene(RenderBackend::TinySkia, &scene, &mut ts).unwrap();
        render_scene(RenderBackend::VelloCpu, &scene, &mut vc).unwrap();

        let total_pixels = (DEFAULT_WIDTH as usize) * (DEFAULT_HEIGHT as usize);
        let mut exact_pixels = 0usize;
        let mut within_1_pixels = 0usize;
        let mut within_2_pixels = 0usize;
        let mut max_diff = 0u8;
        let mut sum_abs_channel_diff = 0u64;

        for (a, b) in ts
            .pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(vc.pixels().as_chunks::<4>().0.iter())
        {
            let dr = a[0].abs_diff(b[0]);
            let dg = a[1].abs_diff(b[1]);
            let db = a[2].abs_diff(b[2]);
            let dmax = dr.max(dg).max(db);
            if dmax == 0 {
                exact_pixels += 1;
            }
            if dmax <= 1 {
                within_1_pixels += 1;
            }
            if dmax <= 2 {
                within_2_pixels += 1;
            }
            max_diff = max_diff.max(dmax);
            sum_abs_channel_diff += u64::from(dr) + u64::from(dg) + u64::from(db);
        }

        let mad = sum_abs_channel_diff as f64 / (total_pixels as f64 * 3.0);
        println!(
            "BACKEND_PARITY exact_pct={:.2} within_1_pct={:.2} within_2_pct={:.2} mean_abs_channel_diff={:.4} max_channel_diff={}",
            (exact_pixels as f64 * 100.0) / total_pixels as f64,
            (within_1_pixels as f64 * 100.0) / total_pixels as f64,
            (within_2_pixels as f64 * 100.0) / total_pixels as f64,
            mad,
            max_diff
        );
    }
}
