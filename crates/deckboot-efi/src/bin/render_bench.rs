#![no_main]
#![no_std]

extern crate alloc;

use alloc::vec::Vec;
use core::time::Duration;

use boot_config::{VERSION, component_banner};
use boot_render::{DEFAULT_HEIGHT, DEFAULT_WIDTH, FrameSurface, RgbaColor, sha256_hex};
use uefi::boot::{OpenProtocolAttributes, OpenProtocolParams};
use uefi::prelude::*;
use uefi::proto::console::gop::{BltOp, BltPixel, BltRegion, GraphicsOutput};
use uefi::proto::console::serial::Serial;

#[cfg(any(feature = "bench-tiny-skia", feature = "bench-vello-cpu"))]
use boot_render::{BootMenuScene, RenderBackend, render_scene, render_selection_change};

#[cfg(any(feature = "bench-tiny-skia", feature = "bench-vello-cpu"))]
const BENCH_ITERATIONS: usize = 5;

#[entry]
fn main() -> Status {
    let _ = uefi::helpers::init();

    let banner = component_banner("render-bench", VERSION);
    uefi::println!("{banner}");

    let tsc_per_ms = calibrate_tsc_per_ms();
    uefi::println!("UEFI_BENCH_META tsc_per_ms={tsc_per_ms}");

    let mut final_surface = match FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT) {
        Some(surface) => surface,
        None => {
            uefi::println!("UEFI_BENCH_ERR failed to allocate 1280x800 surface");
            return Status::OUT_OF_RESOURCES;
        }
    };
    final_surface.clear(RgbaColor::new(14, 19, 32, 255));

    #[cfg(feature = "bench-tiny-skia")]
    run_backend_bench(RenderBackend::TinySkia, tsc_per_ms, &mut final_surface);

    #[cfg(feature = "bench-vello-cpu")]
    run_backend_bench(RenderBackend::VelloCpu, tsc_per_ms, &mut final_surface);

    #[cfg(not(any(feature = "bench-tiny-skia", feature = "bench-vello-cpu")))]
    {
        let baseline_sha = sha256_hex(&final_surface.sha256());
        uefi::println!(
            "UEFI_BENCH backend=baseline width={} height={} full_sha256={}",
            DEFAULT_WIDTH,
            DEFAULT_HEIGHT,
            baseline_sha
        );
    }

    match present_surface_to_gop(&final_surface, tsc_per_ms) {
        Ok((width, height, blit_us)) => {
            // Emit readiness marker directly to COM1 Serial (NOT ConOut) so OVMF's
            // GraphicsConsoleDxe never draws text on top of the blitted GOP frame.
            let msg = alloc::format!(
                "UEFI_BENCH_GOP width={width} height={height} blit_us={blit_us}\r\nUEFI_BENCH_FRAME_READY\r\n"
            );
            write_serial_only(msg.as_bytes());
        }
        Err(msg) => {
            uefi::println!("UEFI_BENCH_GOP_ERR {msg}");
            write_serial_only(b"UEFI_BENCH_FRAME_ERROR\r\n");
        }
    }

    #[cfg(feature = "smoke-shutdown")]
    {
        uefi::runtime::reset(uefi::runtime::ResetType::SHUTDOWN, Status::SUCCESS, None);
    }

    // Hold the rendered 1280x800 frame on GOP until host QMP captures a screendump
    // and either quits QEMU or sends a keypress, with a bounded fallback timeout.
    wait_for_keypress_or_timeout(15_000);
    uefi::runtime::reset(uefi::runtime::ResetType::SHUTDOWN, Status::SUCCESS, None);
    Status::SUCCESS
}

#[cfg(any(feature = "bench-tiny-skia", feature = "bench-vello-cpu"))]
fn run_backend_bench(backend: RenderBackend, tsc_per_ms: u64, out_surface: &mut FrameSurface) {
    let scene = BootMenuScene::milestone0_benchmark();
    let mut surface = match FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT) {
        Some(s) => s,
        None => {
            uefi::println!("UEFI_BENCH_ERR backend={} alloc_failed", backend.name());
            return;
        }
    };

    // 1. Cold first-frame render
    let t0 = read_tsc();
    if let Err(err) = render_scene(backend, &scene, &mut surface) {
        uefi::println!("UEFI_BENCH_ERR backend={} err={err:?}", backend.name());
        return;
    }
    let first_us = ticks_to_us(read_tsc().wrapping_sub(t0), tsc_per_ms);
    let full_sha256 = sha256_hex(&surface.sha256());

    // Keep the initial canonical 1280x800 frame for GOP presentation.
    out_surface.pixels_mut().copy_from_slice(surface.pixels());

    // 2. Warm full-frame renders
    let mut full_us = Vec::with_capacity(BENCH_ITERATIONS);
    for _ in 0..BENCH_ITERATIONS {
        let start = read_tsc();
        let _ = render_scene(backend, &scene, &mut surface);
        full_us.push(ticks_to_us(read_tsc().wrapping_sub(start), tsc_per_ms));
    }

    // 3. Interactive partial selection redraws (0 -> 1 -> 2 -> 3 -> 0 -> 1)
    let mut partial_us = Vec::with_capacity(BENCH_ITERATIONS);
    let mut cur_scene = scene.clone();
    let mut select1_sha256 = alloc::string::String::new();
    let mut partial_matches_full = true;

    for step in 0..BENCH_ITERATIONS {
        let prev = cur_scene.selected_index;
        let next = (prev + 1) % cur_scene.targets.len();
        cur_scene.selected_index = next;

        let start = read_tsc();
        let _ = render_selection_change(backend, &cur_scene, prev, &mut surface);
        partial_us.push(ticks_to_us(read_tsc().wrapping_sub(start), tsc_per_ms));

        if step == 0 {
            select1_sha256 = sha256_hex(&surface.sha256());
            if let Some(mut check_surface) = FrameSurface::try_new(DEFAULT_WIDTH, DEFAULT_HEIGHT) {
                let _ = render_scene(backend, &cur_scene, &mut check_surface);
                if surface.pixels() != check_surface.pixels() {
                    partial_matches_full = false;
                }
            }
        }
    }

    let warm_median_us = median_u64(&mut full_us);
    let warm_min_us = full_us[0];
    let partial_median_us = median_u64(&mut partial_us);
    let partial_min_us = partial_us[0];

    uefi::println!(
        "UEFI_BENCH backend={} width={} height={} iterations={} first_frame_us={} warm_full_median_us={} warm_full_min_us={} partial_median_us={} partial_min_us={} full_sha256={} select1_sha256={} partial_matches_full={}",
        backend.name(),
        DEFAULT_WIDTH,
        DEFAULT_HEIGHT,
        BENCH_ITERATIONS,
        first_us,
        warm_median_us,
        warm_min_us,
        partial_median_us,
        partial_min_us,
        full_sha256,
        select1_sha256,
        partial_matches_full
    );
}

fn present_surface_to_gop(
    surface: &FrameSurface,
    tsc_per_ms: u64,
) -> Result<(usize, usize, u64), &'static str> {
    let gop_handle =
        boot::get_handle_for_protocol::<GraphicsOutput>().map_err(|_| "no GOP protocol handle")?;
    let mut gop = boot::open_protocol_exclusive::<GraphicsOutput>(gop_handle)
        .map_err(|_| "failed to open GOP exclusively")?;

    let target_w = surface.width() as usize;
    let target_h = surface.height() as usize;

    let matching_mode = gop
        .modes()
        .find(|mode| mode.info().resolution() == (target_w, target_h));

    if let Some(mode) = matching_mode {
        if gop.current_mode_info().resolution() != (target_w, target_h) {
            gop.set_mode(&mode)
                .map_err(|_| "failed to set 1280x800 GOP mode")?;
        }
    } else if gop.current_mode_info().resolution() != (target_w, target_h) {
        return Err("1280x800 GOP mode not exposed by firmware");
    }

    let mut blt_buf = Vec::with_capacity(target_w * target_h);
    for px in surface.pixels().as_chunks::<4>().0 {
        blt_buf.push(BltPixel::new(px[0], px[1], px[2]));
    }

    let t0 = read_tsc();
    gop.blt(BltOp::BufferToVideo {
        buffer: &blt_buf,
        src: BltRegion::Full,
        dest: (0, 0),
        dims: (target_w, target_h),
    })
    .map_err(|_| "GOP BufferToVideo blt failed")?;
    let blit_us = ticks_to_us(read_tsc().wrapping_sub(t0), tsc_per_ms);

    Ok((target_w, target_h, blit_us))
}

fn write_serial_only(bytes: &[u8]) {
    let Ok(handles) = boot::find_handles::<Serial>() else {
        return;
    };
    let Some(&handle) = handles.first() else {
        return;
    };
    let params = OpenProtocolParams {
        handle,
        agent: boot::image_handle(),
        controller: None,
    };
    // SAFETY: Non-exclusive GetProtocol read/write to COM1 avoids disconnecting
    // UEFI console drivers and never touches GOP video memory.
    let Ok(mut serial) =
        (unsafe { boot::open_protocol::<Serial>(params, OpenProtocolAttributes::GetProtocol) })
    else {
        return;
    };
    let _ = serial.write_exact(bytes);
}

fn wait_for_keypress_or_timeout(timeout_ms: u64) {
    let step_ms = 25u64;
    let mut elapsed = 0u64;
    while elapsed < timeout_ms {
        let pressed = uefi::system::with_stdin(|stdin| matches!(stdin.read_key(), Ok(Some(_))));
        if pressed {
            break;
        }
        boot::stall(Duration::from_millis(step_ms));
        elapsed += step_ms;
    }
}

#[inline]
fn read_tsc() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: RDTSC is always available on x86_64 UEFI processors.
        unsafe { core::arch::x86_64::_rdtsc() }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

fn calibrate_tsc_per_ms() -> u64 {
    let mut samples = [0u64; 3];
    for sample in &mut samples {
        let t0 = read_tsc();
        boot::stall(Duration::from_millis(50));
        let dt = read_tsc().wrapping_sub(t0);
        *sample = (dt / 50).max(1);
    }
    samples.sort_unstable();
    samples[1]
}

fn ticks_to_us(ticks: u64, tsc_per_ms: u64) -> u64 {
    let scaled = u128::from(ticks) * 1000u128;
    (scaled / u128::from(tsc_per_ms.max(1))) as u64
}

#[cfg(any(feature = "bench-tiny-skia", feature = "bench-vello-cpu"))]
fn median_u64(values: &mut [u64]) -> u64 {
    values.sort_unstable();
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2
    }
}
