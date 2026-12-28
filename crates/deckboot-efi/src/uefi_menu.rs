//! Live UEFI Boot Manager menu runner integrating:
//! - versioned `\EFI\deckboot\deckboot.toml` loading with unconditional ADR-0006 ASCII fallback
//! - SMBIOS hardware-profile + GOP 4-way panel rotation presentation
//! - bounded non-exclusive (`GetProtocol`) polling across `InputEx`, `Input`, `Pointer`,
//!   `AbsolutePointer`, and the optional [`UsbHidNavFallback`] hook
//! - cancellable periodic timer countdown (`#8`) and clean handle/timer teardown before `#6` chainload

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::slice;
use core::time::Duration;

use boot_config::{BootConfig, LoadedConfig, MAX_CONFIG_BYTES, UEFI_CONFIG_PATH, VERSION};
use boot_render::{
    FrameSurface, MenuBanner, PanelRotation, card_hit_index, detect_panel_rotation,
    render_ascii_emergency_screen, render_ascii_emergency_text, sha256_hex,
};
use uefi::boot::{
    self, EventType, OpenProtocolAttributes, OpenProtocolParams, ScopedProtocol, SearchType,
    TimerTrigger, Tpl,
};
use uefi::proto::ProtocolPointer;
use uefi::proto::console::gop::{BltOp, BltPixel, BltRegion, GraphicsOutput, PixelFormat};
use uefi::proto::console::pointer::{AbsolutePointer, Pointer};
use uefi::proto::console::serial::Serial;
use uefi::proto::console::text::{Input, InputEx, Key};
use uefi::proto::device_path::DevicePath;
use uefi::proto::loaded_image::LoadedImage;
use uefi::proto::media::file::{File, FileAttribute, FileInfo, FileMode};
use uefi::proto::media::fs::SimpleFileSystem;
use uefi::system::{self, with_config_table};
use uefi::table::cfg::ConfigTableEntry;
use uefi::{CString16, Handle, Status};

use crate::discovery::{BootTarget, ScanMode};
use crate::menu::{
    MenuAction, MenuController, MenuInputEvent, NoopUsbHidNavFallback, PointerNavFilter,
    RawUefiKey, RenderMode, SmbiosTableSpan, UsbHidNavFallback, extract_smbios_product_name,
    normalize_key, normalize_touch_to_logical, parse_smbios3_entry_point,
    parse_smbios21_entry_point,
};
use crate::uefi_discovery::discover_uefi_targets;

const MAX_SMBIOS_TABLE_LEN: usize = 4 * 1024 * 1024;
const MAX_EVENTS_PER_TICK: usize = 16;
const POLL_INTERVAL_MS: u64 = 50;

/// Startup hooks passed into [`run_menu_session`] by `#6` (chainload error banner) and
/// `#8` (Boot-Loop Guard pause reason).
#[derive(Debug, Clone, Default)]
pub struct UefiMenuOptions {
    pub initial_banner: Option<MenuBanner>,
    pub pause_countdown_reason: Option<String>,
    pub emit_smoke_trace: bool,
}

/// Terminal decision returned to the UEFI entrypoint once the user confirms a Boot Target
/// or requests UEFI Firmware Setup (BIOS).
#[derive(Debug, Clone)]
pub enum MenuSessionOutcome {
    BootTarget {
        target: Box<BootTarget>,
        use_bootnext: bool,
        config: Option<BootConfig>,
    },
    EnterBios,
    Exit,
}

struct GopContext {
    handle: Handle,
    physical_w: u32,
    physical_h: u32,
    rotation: PanelRotation,
}

struct UefiInputHandles {
    con_in_ptr: *mut core::ffi::c_void,
    input: Vec<Handle>,
    input_ex: Vec<Handle>,
    pointer: Vec<Handle>,
    abs_pointer: Vec<Handle>,
}

/// Loads and validates `\EFI\deckboot\deckboot.toml` via read-only `GetProtocol` access,
/// dropping all filesystem handles before returning. Any missing file, I/O failure,
/// size overflow, UTF-8 error, syntax error, or unsupported schema version returns
/// [`LoadedConfig::EmergencyAscii`] per ADR-0006.
#[must_use]
pub fn load_uefi_config() -> LoadedConfig {
    let mut candidate_handles = Vec::new();
    if let Ok(loaded) = open_protocol_get::<LoadedImage>(boot::image_handle())
        && let Some(dev_handle) = loaded.device()
    {
        candidate_handles.push(dev_handle);
    }
    if let Ok(all_sfs) = boot::locate_handle_buffer(SearchType::from_proto::<SimpleFileSystem>()) {
        for &handle in all_sfs.iter() {
            if !candidate_handles.contains(&handle) {
                candidate_handles.push(handle);
            }
        }
    }

    let Ok(path16) = CString16::try_from(UEFI_CONFIG_PATH) else {
        return LoadedConfig::EmergencyAscii {
            reason: String::from("Internal error: invalid UEFI config path"),
        };
    };

    let mut last_io_error: Option<String> = None;
    for handle in candidate_handles {
        match read_config_from_volume(handle, &path16) {
            VolumeConfigRead::Found(bytes) => return LoadedConfig::from_raw_result(Ok(bytes)),
            VolumeConfigRead::TooLarge(size) => {
                return LoadedConfig::EmergencyAscii {
                    reason: format!(
                        "Config too large ({size} bytes > {MAX_CONFIG_BYTES} byte limit)"
                    ),
                };
            }
            VolumeConfigRead::NotFound => {}
            VolumeConfigRead::IoError(msg) => {
                last_io_error = Some(msg);
            }
        }
    }

    if let Some(err) = last_io_error {
        return LoadedConfig::EmergencyAscii { reason: err };
    }

    LoadedConfig::EmergencyAscii {
        reason: format!("Config missing: {UEFI_CONFIG_PATH}"),
    }
}

enum VolumeConfigRead {
    Found(Vec<u8>),
    TooLarge(u64),
    NotFound,
    IoError(String),
}

fn read_config_from_volume(handle: Handle, path16: &CString16) -> VolumeConfigRead {
    let Ok(mut sfs) = open_protocol_get::<SimpleFileSystem>(handle) else {
        return VolumeConfigRead::NotFound;
    };
    let Ok(mut root) = sfs.open_volume() else {
        return VolumeConfigRead::IoError(String::from("Failed to open ESP volume for config"));
    };
    let file_handle = match root.open(path16, FileMode::Read, FileAttribute::empty()) {
        Ok(fh) => fh,
        Err(err) if err.status() == Status::NOT_FOUND => return VolumeConfigRead::NotFound,
        Err(err) => {
            return VolumeConfigRead::IoError(format!(
                "Failed to open {UEFI_CONFIG_PATH}: {:?}",
                err.status()
            ));
        }
    };
    let Some(mut file) = file_handle.into_regular_file() else {
        return VolumeConfigRead::IoError(format!("{UEFI_CONFIG_PATH} is not a regular file"));
    };

    if let Ok(info) = file.get_boxed_info::<FileInfo>() {
        let size = info.file_size();
        if size > MAX_CONFIG_BYTES as u64 {
            return VolumeConfigRead::TooLarge(size);
        }
    }

    let limit = MAX_CONFIG_BYTES + 1;
    let mut out = Vec::new();
    let mut chunk = vec![0u8; 4096];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                out.extend_from_slice(&chunk[..n]);
                if out.len() > limit {
                    return VolumeConfigRead::TooLarge(out.len() as u64);
                }
            }
            Err(err) => {
                return VolumeConfigRead::IoError(format!(
                    "Failed to read {UEFI_CONFIG_PATH}: {:?}",
                    err.status()
                ));
            }
        }
    }

    VolumeConfigRead::Found(out)
}

/// Reads the SMBIOS Type 1 product name (or Type 2 board product) from UEFI configuration tables
/// using read-only anchor + checksum + length validation.
#[must_use]
pub fn probe_smbios_product_name() -> Option<String> {
    let mut smbios3_ptr = None;
    let mut smbios2_ptr = None;
    with_config_table(|entries| {
        for entry in entries {
            if entry.guid == ConfigTableEntry::SMBIOS3_GUID && !entry.address.is_null() {
                smbios3_ptr = Some(entry.address.cast::<u8>());
            } else if entry.guid == ConfigTableEntry::SMBIOS_GUID && !entry.address.is_null() {
                smbios2_ptr = Some(entry.address.cast::<u8>());
            }
        }
    });

    if let Some(ptr) = smbios3_ptr
        && let Some(span) = read_smbios3_span(ptr)
        && let Some(name) = read_smbios_table_product(span)
    {
        return Some(name);
    }
    if let Some(ptr) = smbios2_ptr
        && let Some(span) = read_smbios21_span(ptr)
        && let Some(name) = read_smbios_table_product(span)
    {
        return Some(name);
    }
    None
}

fn read_smbios3_span(ptr: *const u8) -> Option<SmbiosTableSpan> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Non-null UEFI configuration table entry for SMBIOS3_GUID; verify 5-byte anchor first.
    let anchor = unsafe { slice::from_raw_parts(ptr, 5) };
    if anchor != b"_SM3_" {
        return None;
    }
    // SAFETY: `_SM3_` matched; fixed 24-byte SMBIOS 3.0 entry point header is present.
    let header = unsafe { slice::from_raw_parts(ptr, 24) };
    let ep_len = usize::from(header[6]);
    if !(24..=64).contains(&ep_len) {
        return None;
    }
    // SAFETY: `_SM3_` anchor verified and `ep_len` is bounded within `[24, 64]`.
    let bytes = unsafe { slice::from_raw_parts(ptr, ep_len) };
    parse_smbios3_entry_point(bytes)
}

fn read_smbios21_span(ptr: *const u8) -> Option<SmbiosTableSpan> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Non-null UEFI configuration table entry for SMBIOS_GUID; verify 4-byte anchor first.
    let anchor = unsafe { slice::from_raw_parts(ptr, 4) };
    if anchor != b"_SM_" {
        return None;
    }
    // SAFETY: `_SM_` matched; fixed 31-byte SMBIOS 2.1 entry point header is present.
    let header = unsafe { slice::from_raw_parts(ptr, 31) };
    if &header[16..21] != b"_DMI_" {
        return None;
    }
    let ep_len = usize::from(header[5]);
    if !(31..=64).contains(&ep_len) {
        return None;
    }
    // SAFETY: `_SM_` and `_DMI_` anchors verified and `ep_len` is bounded within `[31, 64]`.
    let bytes = unsafe { slice::from_raw_parts(ptr, ep_len) };
    parse_smbios21_entry_point(bytes)
}

fn read_smbios_table_product(span: SmbiosTableSpan) -> Option<String> {
    let end_addr = span.table_address.checked_add(span.table_length as u64)?;
    let addr = usize::try_from(span.table_address).ok()?;
    if addr == 0
        || span.table_length == 0
        || span.table_length > MAX_SMBIOS_TABLE_LEN
        || end_addr > usize::MAX as u64
    {
        return None;
    }
    // SAFETY: `span` passed anchor + checksum checks, `addr` is non-null, length is bounded
    // within 4 MiB, and `addr + length` does not overflow `usize`.
    let table = unsafe { slice::from_raw_parts(addr as *const u8, span.table_length) };
    extract_smbios_product_name(table)
}

/// Runs the interactive UEFI Boot Manager menu session with the default no-op USB HID hook.
#[must_use]
pub fn run_menu_session(options: UefiMenuOptions) -> MenuSessionOutcome {
    let mut noop_hid = NoopUsbHidNavFallback;
    run_menu_session_with_hid(options, &mut noop_hid)
}

/// Runs the interactive UEFI Boot Manager menu session with an injectable
/// [`UsbHidNavFallback`] poller (activatable if Ticket #2 real-hardware evidence requires it).
#[must_use]
pub fn run_menu_session_with_hid<H: UsbHidNavFallback>(
    options: UefiMenuOptions,
    hid_fallback: &mut H,
) -> MenuSessionOutcome {
    // Disarm the UEFI 5-minute firmware watchdog so idling in the menu never resets the device.
    let _ = boot::set_watchdog_timer(0, 0x10000, None);

    let smbios_product = probe_smbios_product_name();
    let loaded_config = load_uefi_config();
    let initial_scan_mode = match &loaded_config {
        LoadedConfig::Graphical(cfg) => ScanMode::from_auto_deep_scan(cfg.auto_deep_scan),
        LoadedConfig::EmergencyAscii { .. } => ScanMode::Fast,
    };

    if options.emit_smoke_trace {
        let product_str = smbios_product.as_deref().unwrap_or("<unknown>");
        match &loaded_config {
            LoadedConfig::Graphical(cfg) => write_diag_line(
                true,
                &format!(
                    "[MENU_BOOT] config=graphical smbios_product=\"{product_str}\" timeout_secs={} rotation={} auto_deep_scan={}",
                    cfg.timeout_secs,
                    cfg.rotation.as_toml_str(),
                    cfg.auto_deep_scan
                ),
            ),
            LoadedConfig::EmergencyAscii { reason } => write_diag_line(
                true,
                &format!(
                    "[MENU_BOOT] config=ascii_emergency smbios_product=\"{product_str}\" reason=\"{reason}\""
                ),
            ),
        }
    }

    let report = discover_uefi_targets(initial_scan_mode);
    let mut gop_ctx = select_primary_gop(smbios_product.as_deref(), &loaded_config);

    let mut controller = MenuController::new(loaded_config, report, gop_ctx.is_some());
    if let Some(reason) = options.pause_countdown_reason {
        controller.pause_countdown(reason);
    } else if let Some(banner) = options.initial_banner {
        match banner.level {
            boot_render::BannerLevel::Error => controller.set_error_banner(banner.text),
            boot_render::BannerLevel::Warning => controller.set_warning_banner(banner.text),
            boot_render::BannerLevel::Info => {}
        }
    }

    let mut input_handles = collect_input_handles();
    let mut pointer_filter = PointerNavFilter::default();
    let mut prev_touch_active = false;
    let mut blt_scratch = Vec::new();

    // Render initial frame before polling inputs.
    present_menu_frame(
        &mut controller,
        gop_ctx.as_ref(),
        &mut blt_scratch,
        options.emit_smoke_trace,
    );
    if options.emit_smoke_trace {
        write_diag_line(gop_ctx.is_some(), "[MENU_READY]");
    }

    // Create periodic 50ms UEFI timer event for countdown pacing (cleanly cancelled on exit).
    // SAFETY: `EventType::TIMER` with no notification callback is safe in UEFI boot services.
    let timer_event =
        unsafe { boot::create_event(EventType::TIMER, Tpl::APPLICATION, None, None) }.ok();
    if let Some(ref timer) = timer_event {
        let _ = boot::set_timer(
            timer,
            TimerTrigger::Periodic(Duration::from_millis(POLL_INTERVAL_MS)),
        );
    }

    let mut elapsed_ms = 0u64;
    let mut batch = Vec::new();
    let outcome = loop {
        batch.clear();
        poll_uefi_inputs(
            &input_handles,
            gop_ctx.as_ref(),
            &controller,
            &mut pointer_filter,
            &mut prev_touch_active,
            hid_fallback,
            &mut batch,
        );

        let mut needs_redraw = false;
        let mut terminal_outcome: Option<MenuSessionOutcome> = None;

        for event in batch.drain(..) {
            if options.emit_smoke_trace {
                write_diag_line(
                    gop_ctx.is_some(),
                    &format!("[MENU_INPUT] event={}", event.as_str()),
                );
            }
            match controller.handle_input(event) {
                MenuAction::None => {}
                MenuAction::Redraw => {
                    needs_redraw = true;
                }
                MenuAction::RequestDeepScan => {
                    present_menu_frame(
                        &mut controller,
                        gop_ctx.as_ref(),
                        &mut blt_scratch,
                        options.emit_smoke_trace,
                    );
                    let deep_report = discover_uefi_targets(ScanMode::Deep);
                    controller.apply_discovery_report(deep_report);
                    // Refresh input handles after ConnectController so newly attached USB devices work.
                    input_handles = collect_input_handles();
                    if let Some(ctx) = gop_ctx.as_mut() {
                        ctx.rotation = detect_panel_rotation(
                            smbios_product.as_deref(),
                            ctx.physical_w,
                            ctx.physical_h,
                            controller.rotation_setting(),
                        );
                    }
                    if options.emit_smoke_trace {
                        write_diag_line(
                            gop_ctx.is_some(),
                            &format!(
                                "[MENU_ACTION] deep_scan targets={} selected={}",
                                controller.targets().len(),
                                controller.selected_index()
                            ),
                        );
                    }
                    needs_redraw = true;
                }
                MenuAction::RequestBiosSetup => {
                    if options.emit_smoke_trace {
                        write_diag_line(gop_ctx.is_some(), "[MENU_ACTION] bios_setup");
                        needs_redraw = true;
                    } else {
                        terminal_outcome = Some(MenuSessionOutcome::EnterBios);
                        break;
                    }
                }
                MenuAction::BootTarget {
                    target,
                    use_bootnext,
                } => {
                    if options.emit_smoke_trace {
                        write_diag_line(
                            gop_ctx.is_some(),
                            &format!(
                                "[MENU_ACTION] boot target_id={} label=\"{}\" path={} bootnext={}",
                                target.id, target.label, target.file_path, use_bootnext
                            ),
                        );
                    }
                    terminal_outcome = Some(MenuSessionOutcome::BootTarget {
                        target,
                        use_bootnext,
                        config: controller.config().cloned(),
                    });
                    break;
                }
            }
        }

        if let Some(done) = terminal_outcome {
            break done;
        }

        // Advance countdown only when periodic timer fires (or fallback stall cadence).
        let ticked = match timer_event {
            Some(ref timer) => boot::check_event(timer).unwrap_or(false),
            None => true,
        };
        if ticked {
            elapsed_ms = elapsed_ms.saturating_add(POLL_INTERVAL_MS);
            if elapsed_ms >= 1000 {
                elapsed_ms %= 1000;
                match controller.tick_countdown_second() {
                    MenuAction::Redraw => needs_redraw = true,
                    MenuAction::BootTarget {
                        target,
                        use_bootnext,
                    } => {
                        break MenuSessionOutcome::BootTarget {
                            target,
                            use_bootnext,
                            config: controller.config().cloned(),
                        };
                    }
                    MenuAction::None
                    | MenuAction::RequestDeepScan
                    | MenuAction::RequestBiosSetup => {}
                }
            }
        }

        if needs_redraw {
            present_menu_frame(
                &mut controller,
                gop_ctx.as_ref(),
                &mut blt_scratch,
                options.emit_smoke_trace,
            );
        }

        boot::stall(Duration::from_millis(16));
    };

    if let Some(timer) = timer_event {
        let _ = boot::set_timer(&timer, TimerTrigger::Cancel);
        let _ = boot::close_event(timer);
    }

    outcome
}

fn select_primary_gop(smbios_product: Option<&str>, loaded: &LoadedConfig) -> Option<GopContext> {
    let handles = boot::find_handles::<GraphicsOutput>().unwrap_or_default();
    if handles.is_empty() {
        return None;
    }

    let preferred_handle = handles
        .iter()
        .copied()
        .find(|&h| open_protocol_get::<DevicePath>(h).is_ok())
        .unwrap_or(handles[0]);

    let gop = open_protocol_get::<GraphicsOutput>(preferred_handle).ok()?;
    let (w, h) = gop.current_mode_info().resolution();
    let physical_w = u32::try_from(w).ok()?;
    let physical_h = u32::try_from(h).ok()?;
    if physical_w == 0 || physical_h == 0 {
        return None;
    }

    let override_setting = match loaded {
        LoadedConfig::Graphical(cfg) => cfg.rotation,
        LoadedConfig::EmergencyAscii { .. } => boot_config::RotationSetting::Auto,
    };
    let rotation = detect_panel_rotation(smbios_product, physical_w, physical_h, override_setting);

    Some(GopContext {
        handle: preferred_handle,
        physical_w,
        physical_h,
        rotation,
    })
}

fn present_menu_frame(
    controller: &mut MenuController,
    gop_ctx: Option<&GopContext>,
    blt_scratch: &mut Vec<BltPixel>,
    emit_smoke_trace: bool,
) {
    let Some(ctx) = gop_ctx else {
        // Headless fallback: print pure ASCII emergency menu to ConOut.
        let ascii = controller.build_ascii_view(VERSION);
        let _ = system::with_stdout(|stdout| stdout.clear());
        for line in render_ascii_emergency_text(&ascii) {
            uefi::println!("{line}");
        }
        if emit_smoke_trace {
            let label = controller
                .selected_target()
                .map_or("-", |t| t.label.as_str());
            uefi::println!(
                "[MENU_RENDER] mode=ascii_console gop=none targets={} selected={} label=\"{label}\"",
                controller.targets().len(),
                controller.selected_index(),
            );
        }
        return;
    };

    let surface = render_surface_for_gop(controller, ctx);
    let method = match (&surface, open_protocol_get::<GraphicsOutput>(ctx.handle)) {
        (Some(frame), Ok(mut gop)) => blit_surface_to_gop(&mut gop, frame, blt_scratch),
        _ => "fallback-console",
    };

    if method == "fallback-console" {
        let ascii = controller.build_ascii_view(VERSION);
        for line in render_ascii_emergency_text(&ascii) {
            uefi::println!("{line}");
        }
    }

    if emit_smoke_trace {
        let mode_tag = match controller.mode() {
            RenderMode::Graphical => "graphical",
            RenderMode::AsciiEmergency { .. } => "ascii_emergency",
        };
        let sha = surface
            .as_ref()
            .map_or_else(|| String::from("none"), |s| sha256_hex(&s.sha256()));
        let label = controller
            .selected_target()
            .map_or("-", |t| t.label.as_str());
        let bn = controller
            .selected_target()
            .is_some_and(|t| controller.is_bootnext_enabled(&t.id));
        write_diag_line(
            true,
            &format!(
                "[MENU_RENDER] mode={mode_tag} gop={}x{} rotation=\"{}\" via={method} targets={} selected={} label=\"{label}\" bootnext={bn} sha256={sha}",
                ctx.physical_w,
                ctx.physical_h,
                ctx.rotation.as_str(),
                controller.targets().len(),
                controller.selected_index(),
            ),
        );
        if controller.is_emergency_ascii() {
            let ascii = controller.build_ascii_view(VERSION);
            for line in render_ascii_emergency_text(&ascii) {
                write_diag_line(true, &format!("[ASCII_LINE] {line}"));
            }
        }
    }
}

fn render_surface_for_gop(
    controller: &mut MenuController,
    ctx: &GopContext,
) -> Option<FrameSurface> {
    if !controller.is_emergency_ascii() {
        #[cfg(feature = "gui-tiny-skia")]
        {
            let panel_hint = format!(
                "Panel: {}x{} ({}) | Scan: {}",
                ctx.physical_w,
                ctx.physical_h,
                ctx.rotation.as_str(),
                controller.last_scan_mode().as_str()
            );
            let view = controller.build_graphical_view(VERSION, Some(panel_hint));
            match boot_render::render_graphical_menu_for_physical(
                &view,
                ctx.physical_w,
                ctx.physical_h,
                ctx.rotation,
            ) {
                Ok(surface) => return Some(surface),
                Err(err) => {
                    controller.degrade_to_ascii(format!("Graphical renderer failed: {err:?}"));
                }
            }
        }
        #[cfg(not(feature = "gui-tiny-skia"))]
        {
            controller.degrade_to_ascii("Graphical renderer backend disabled in build");
        }
    }

    let ascii = controller.build_ascii_view(VERSION);
    render_ascii_emergency_screen(&ascii, ctx.physical_w, ctx.physical_h, ctx.rotation)
}

fn blit_surface_to_gop(
    gop: &mut GraphicsOutput,
    surface: &FrameSurface,
    blt_scratch: &mut Vec<BltPixel>,
) -> &'static str {
    let width = surface.width() as usize;
    let height = surface.height() as usize;
    let px_count = width.saturating_mul(height);

    blt_scratch.clear();
    blt_scratch.reserve(px_count.saturating_sub(blt_scratch.capacity()));
    for px in surface.pixels().as_chunks::<4>().0 {
        blt_scratch.push(BltPixel::new(px[0], px[1], px[2]));
    }

    if gop
        .blt(BltOp::BufferToVideo {
            buffer: blt_scratch,
            src: BltRegion::Full,
            dest: (0, 0),
            dims: (width, height),
        })
        .is_ok()
    {
        return "blt";
    }

    let info = gop.current_mode_info();
    let fmt = info.pixel_format();
    if fmt == PixelFormat::BltOnly {
        return "blt-failed";
    }

    let stride = info.stride();
    let mask = info.pixel_bitmask();
    let mut fb = gop.frame_buffer();
    if fb.as_mut_ptr().is_null() {
        return "framebuffer-null";
    }
    let fb_size = fb.size();
    let src = surface.pixels();
    for y in 0..height {
        for x in 0..width {
            let src_off = (y * width + x) * 4;
            let bytes = match fmt {
                PixelFormat::Bgr => [src[src_off + 2], src[src_off + 1], src[src_off], 0],
                PixelFormat::Rgb => [src[src_off], src[src_off + 1], src[src_off + 2], 0],
                PixelFormat::Bitmask => {
                    if let Some(m) = mask {
                        let word = pack_channel(src[src_off], m.red)
                            | pack_channel(src[src_off + 1], m.green)
                            | pack_channel(src[src_off + 2], m.blue);
                        word.to_le_bytes()
                    } else {
                        [src[src_off + 2], src[src_off + 1], src[src_off], 0]
                    }
                }
                PixelFormat::BltOnly => continue,
            };
            let Some(byte_offset) = y
                .checked_mul(stride)
                .and_then(|row| row.checked_add(x))
                .and_then(|p| p.checked_mul(4))
            else {
                continue;
            };
            let Some(end_offset) = byte_offset.checked_add(4) else {
                continue;
            };
            if end_offset <= fb_size {
                // SAFETY: `fb.as_mut_ptr()` is non-null, `[u8; 4]` requires 1-byte alignment,
                // and `byte_offset..end_offset` is bounds-checked within `fb_size`.
                unsafe { fb.write_value::<[u8; 4]>(byte_offset, bytes) };
            }
        }
    }
    "framebuffer"
}

const fn pack_channel(value: u8, mask: u32) -> u32 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let shifted_mask = mask >> shift;
    let bits = shifted_mask.count_ones();
    let scaled = if bits >= 8 {
        (value as u32) << (bits - 8)
    } else {
        (value as u32) >> (8 - bits)
    };
    (scaled & shifted_mask) << shift
}

fn con_in_handle_ptr() -> *mut core::ffi::c_void {
    if let Some(st) = uefi::table::system_table_raw() {
        // SAFETY: System table pointer is valid while UEFI boot services are active.
        unsafe { st.as_ref().stdin_handle }
    } else {
        core::ptr::null_mut()
    }
}

fn collect_input_handles() -> UefiInputHandles {
    UefiInputHandles {
        con_in_ptr: con_in_handle_ptr(),
        input: boot::find_handles::<Input>().unwrap_or_default(),
        input_ex: boot::find_handles::<InputEx>().unwrap_or_default(),
        pointer: boot::find_handles::<Pointer>().unwrap_or_default(),
        abs_pointer: boot::find_handles::<AbsolutePointer>().unwrap_or_default(),
    }
}

fn map_uefi_key(key: Key) -> RawUefiKey {
    match key {
        Key::Printable(ch) => RawUefiKey::Printable(u16::from(ch)),
        Key::Special(scan) => RawUefiKey::Special(scan.0),
    }
}

fn poll_uefi_inputs<H: UsbHidNavFallback>(
    handles: &UefiInputHandles,
    gop_ctx: Option<&GopContext>,
    controller: &MenuController,
    pointer_filter: &mut PointerNavFilter,
    prev_touch_active: &mut bool,
    hid_fallback: &mut H,
    out: &mut Vec<MenuInputEvent>,
) {
    // 1. Poll ConIn first (OVMF ConSplitter aggregates serial + USB keyboard reliably without
    //    double-consuming events; prefer InputEx when exposed on ConIn).
    let mut polled_con_in = false;
    for &handle in &handles.input_ex {
        if handle.as_ptr() != handles.con_in_ptr {
            continue;
        }
        polled_con_in = true;
        if let Ok(mut ex) = open_protocol_get::<InputEx>(handle) {
            for _ in 0..MAX_EVENTS_PER_TICK {
                let Ok(Some(data)) = ex.read_key() else {
                    break;
                };
                if let Some(ev) = normalize_key(map_uefi_key(data.key)) {
                    out.push(ev);
                }
            }
        }
    }
    if !polled_con_in {
        system::with_stdin(|stdin| {
            for _ in 0..MAX_EVENTS_PER_TICK {
                let Ok(Some(key)) = stdin.read_key() else {
                    break;
                };
                if let Some(ev) = normalize_key(map_uefi_key(key)) {
                    out.push(ev);
                }
            }
        });
    }

    // 2. Poll any non-ConIn InputEx / Input handles not aggregated by ConSplitter (bounded).
    for &handle in &handles.input_ex {
        if handle.as_ptr() == handles.con_in_ptr {
            continue;
        }
        if let Ok(mut ex) = open_protocol_get::<InputEx>(handle) {
            for _ in 0..MAX_EVENTS_PER_TICK {
                let Ok(Some(data)) = ex.read_key() else {
                    break;
                };
                if let Some(ev) = normalize_key(map_uefi_key(data.key)) {
                    out.push(ev);
                }
            }
        }
    }
    for &handle in &handles.input {
        if handle.as_ptr() == handles.con_in_ptr || handles.input_ex.contains(&handle) {
            continue;
        }
        if let Ok(mut inp) = open_protocol_get::<Input>(handle) {
            for _ in 0..MAX_EVENTS_PER_TICK {
                let Ok(Some(key)) = inp.read_key() else {
                    break;
                };
                if let Some(ev) = normalize_key(map_uefi_key(key)) {
                    out.push(ev);
                }
            }
        }
    }

    // 3. Poll SimplePointer handles (single bounded read per handle).
    for &handle in &handles.pointer {
        if let Ok(mut ptr) = open_protocol_get::<Pointer>(handle)
            && let Ok(Some(state)) = ptr.read_state()
            && let Some(ev) =
                pointer_filter.feed(state.relative_movement_y, bool::from(state.left_button))
        {
            out.push(ev);
        }
    }

    // 4. Poll AbsolutePointer touchscreen handles (single bounded read per handle),
    //    mapping raw coordinates through inverse PanelRotation into logical menu card hit-tests.
    if let Some(ctx) = gop_ctx {
        for &handle in &handles.abs_pointer {
            if let Ok(mut abs) = open_protocol_get::<AbsolutePointer>(handle) {
                let mode = *abs.mode();
                if let Ok(Some(state)) = abs.read_state() {
                    let active = (state.active_buttons & 0x1) != 0;
                    let rising_tap = active && !*prev_touch_active;
                    *prev_touch_active = active;
                    if rising_tap
                        && let Some((lx, ly)) = normalize_touch_to_logical(
                            state.current_x,
                            state.current_y,
                            mode.absolute_min_x,
                            mode.absolute_max_x,
                            mode.absolute_min_y,
                            mode.absolute_max_y,
                            ctx.physical_w,
                            ctx.physical_h,
                            ctx.rotation,
                        )
                    {
                        let (lw, lh) = ctx
                            .rotation
                            .logical_dimensions(ctx.physical_w, ctx.physical_h);
                        let view = controller.build_graphical_view(VERSION, None);
                        if let Some(hit) = card_hit_index(&view, lw, lh, lx, ly) {
                            if hit == controller.selected_index() {
                                out.push(MenuInputEvent::ActivateIndex(hit));
                            } else {
                                out.push(MenuInputEvent::SelectIndex(hit));
                            }
                        } else {
                            out.push(MenuInputEvent::CancelCountdown);
                        }
                    }
                }
            }
        }
    }

    // 5. Optional USB HID controller fallback poll (no-op unless enabled after #2).
    if let Some(ev) = hid_fallback.poll_nav_event() {
        out.push(ev);
    }
}

fn write_diag_line(prefer_serial_only: bool, line: &str) {
    if prefer_serial_only
        && let Ok(handles) = boot::find_handles::<Serial>()
        && let Some(&handle) = handles.first()
        && let Ok(mut serial) = open_protocol_get::<Serial>(handle)
    {
        let _ = writeln!(serial, "{line}\r");
        return;
    }
    uefi::println!("{line}");
}

fn open_protocol_get<P: ProtocolPointer + ?Sized>(
    handle: Handle,
) -> uefi::Result<ScopedProtocol<P>> {
    let params = OpenProtocolParams {
        handle,
        agent: boot::image_handle(),
        controller: None,
    };
    // SAFETY: `OpenProtocolAttributes::GetProtocol` does not disconnect firmware drivers
    // attached `ByDriver` and never acquires exclusive ownership. UEFI boot services run
    // single-threaded and every returned `ScopedProtocol<P>` is short-lived and dropped
    // before returning so no aliased `&mut P` coexists and no handles leak before chainload.
    unsafe { boot::open_protocol::<P>(params, OpenProtocolAttributes::GetProtocol) }
}
