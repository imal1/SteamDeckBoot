#![cfg_attr(target_os = "uefi", no_main)]
#![cfg_attr(target_os = "uefi", no_std)]

#[cfg(target_os = "uefi")]
mod uefi_app {
    extern crate alloc;

    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::slice;
    use core::time::Duration;

    use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams, ScopedProtocol};
    use uefi::prelude::*;
    use uefi::proto::ProtocolPointer;
    use uefi::proto::console::gop::{
        BltOp, BltPixel, BltRegion, EdidActive, EdidDiscovered, GraphicsOutput, PixelFormat,
    };
    use uefi::proto::console::pointer::{AbsolutePointer, Pointer};
    use uefi::proto::console::text::{Input, InputEx};
    use uefi::proto::device_path::DevicePath;
    use uefi::proto::usb::io::UsbIo;
    use uefi::system::{self, with_config_table};
    use uefi::table::cfg::ConfigTableEntry;

    use uefi_probe::edid::{EdidSummary, parse_edid};
    use uefi_probe::input::EventRing;
    use uefi_probe::orientation::{
        GopModeSummary, GopPixelFormat, Rgb, encode_pixel, verify_corner_markers,
    };
    use uefi_probe::pattern::{Canvas, corner_sample_points, render_orientation_pattern};
    use uefi_probe::report::{
        GopDisplayReport, InputDeviceInventory, ProbeReport,
        format_screen_summary_lines_for_display, format_serial_report,
    };
    use uefi_probe::smbios::{
        SmbiosEntryPoint, SmbiosSpecVersion, SmbiosSystemInfo, parse_entry_point_21,
        parse_entry_point_30, parse_system_info,
    };
    use uefi_probe::usb::{UsbEndpointInfo, UsbInterfaceInfo};

    #[cfg(not(feature = "smoke-shutdown"))]
    use core::fmt::Write as _;
    #[cfg(not(feature = "smoke-shutdown"))]
    use uefi::proto::console::serial::Serial;
    #[cfg(not(feature = "smoke-shutdown"))]
    use uefi::proto::console::text::Key;
    #[cfg(not(feature = "smoke-shutdown"))]
    use uefi_probe::input::{KeyCode, ProbeInputEvent, format_input_event, is_exit_event};

    const MAX_SMBIOS_TABLE_LEN: usize = 4 * 1024 * 1024;
    const MAX_LIVE_EVENTS: usize = 8;
    #[cfg(not(feature = "smoke-shutdown"))]
    const MAX_KEY_EVENTS_PER_TICK: usize = 16;

    struct DisplayRenderTarget {
        handle: Handle,
        display_index: usize,
        has_device_path: bool,
        summary_lines: Vec<String>,
    }

    #[entry]
    fn main() -> Status {
        let _ = uefi::helpers::init();

        let (smbios_spec, smbios) = probe_smbios();
        let (gop_handles, displays) = probe_gop_displays();
        let (input_handles, input) = probe_input_inventory();
        let usb_interfaces = probe_usb_interfaces();

        let report = ProbeReport {
            smbios_spec,
            smbios,
            displays,
            input,
            usb_interfaces,
        };

        // 1. Emit structured text report before GOP graphics draw so ConOut/serial
        //    receives the full snapshot cleanly.
        let serial_report = format_serial_report(&report);
        uefi::println!("{serial_report}");
        uefi::println!(
            "[FIRMWARE] vendor={} uefi_rev={}",
            system::firmware_vendor(),
            system::uefi_revision()
        );

        // 2. Build per-display render targets and draw initial orientation pattern +
        //    corner verification (preferring physical GOP handles with DevicePath over
        //    virtual ConSplitter handles when physical handles exist).
        let render_targets = build_render_targets(&gop_handles, &report);
        let event_ring = EventRing::new(MAX_LIVE_EVENTS);
        let mut blt_scratch = Vec::new();
        let draw_logs =
            render_displays(&render_targets, event_ring.lines(), true, &mut blt_scratch);

        #[cfg(feature = "smoke-shutdown")]
        {
            let _ = input_handles;
            if draw_logs.is_empty() {
                uefi::println!("[GOP_DRAW] displays=0 (headless mode)");
            } else {
                for line in &draw_logs {
                    uefi::println!("{line}");
                }
            }
            uefi::println!(
                "[PROBE_COMPLETE] read-only probe finished; requesting clean UEFI shutdown."
            );
            uefi::runtime::reset(uefi::runtime::ResetType::SHUTDOWN, Status::SUCCESS, None);
            loop {
                boot::stall(Duration::from_millis(100));
            }
        }

        #[cfg(not(feature = "smoke-shutdown"))]
        {
            emit_post_draw_logs(&draw_logs, render_targets.is_empty());
            run_interactive_loop(&render_targets, &input_handles, event_ring, blt_scratch)
        }
    }

    fn build_render_targets(
        gop_handles: &[Handle],
        report: &ProbeReport,
    ) -> Vec<DisplayRenderTarget> {
        let all_targets: Vec<DisplayRenderTarget> = gop_handles
            .iter()
            .zip(report.displays.iter())
            .enumerate()
            .map(|(idx, (&handle, disp))| DisplayRenderTarget {
                handle,
                display_index: disp.handle_index,
                has_device_path: disp.device_path.is_some(),
                summary_lines: format_screen_summary_lines_for_display(report, idx),
            })
            .collect();

        if all_targets.iter().any(|t| t.has_device_path) {
            all_targets
                .into_iter()
                .filter(|t| t.has_device_path)
                .collect()
        } else {
            all_targets
        }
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
        // attached `ByDriver` and does not acquire firmware-level exclusivity. Soundness holds
        // because UEFI boot services execute single-threaded, this probe never uninstalls or
        // relocates protocols (no `ConnectController`/`DisconnectController`/`ExitBootServices`),
        // every returned `ScopedProtocol<P>` is short-lived and dropped before reopening the
        // same `(handle, P)` pair (preventing aliased `&mut P` references), and any mutating
        // calls (GOP blits, COM1 serial writes, and polling input queues) safely interleave
        // with firmware console/USB drivers without mutating NVRAM or disk storage.
        unsafe { boot::open_protocol::<P>(params, OpenProtocolAttributes::GetProtocol) }
    }

    fn device_path_text(handle: Handle) -> Option<String> {
        let dp = open_protocol_get::<DevicePath>(handle).ok()?;
        let rendered = format!("{dp}");
        if rendered.is_empty() {
            None
        } else {
            Some(rendered)
        }
    }

    fn probe_smbios() -> (Option<SmbiosSpecVersion>, SmbiosSystemInfo) {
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
            && let Some(parsed) = read_smbios3(ptr)
        {
            return parsed;
        }
        if let Some(ptr) = smbios2_ptr
            && let Some(parsed) = read_smbios21(ptr)
        {
            return parsed;
        }

        (None, SmbiosSystemInfo::default())
    }

    fn read_smbios_table(ep: SmbiosEntryPoint) -> (Option<SmbiosSpecVersion>, SmbiosSystemInfo) {
        let Some(end_addr) = ep.table_address.checked_add(ep.table_length as u64) else {
            return (Some(ep.spec), SmbiosSystemInfo::default());
        };
        let Ok(table_addr) = usize::try_from(ep.table_address) else {
            return (Some(ep.spec), SmbiosSystemInfo::default());
        };
        if table_addr == 0
            || ep.table_length == 0
            || ep.table_length > MAX_SMBIOS_TABLE_LEN
            || end_addr > usize::MAX as u64
        {
            return (Some(ep.spec), SmbiosSystemInfo::default());
        }
        // SAFETY: `ep` passed anchor and checksum validation, `table_addr` is non-null,
        // `ep.table_length` is bounded by `MAX_SMBIOS_TABLE_LEN` (4 MiB <= `isize::MAX`), and
        // `table_addr + ep.table_length` does not overflow `usize`. The SMBIOS structure table
        // is firmware-owned readable memory for the lifetime of UEFI boot services.
        let table = unsafe { slice::from_raw_parts(table_addr as *const u8, ep.table_length) };
        (Some(ep.spec), parse_system_info(table))
    }

    fn read_smbios3(ptr: *const u8) -> Option<(Option<SmbiosSpecVersion>, SmbiosSystemInfo)> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: Non-null UEFI configuration table entry for SMBIOS3_GUID; inspect the 5-byte
        // anchor before trusting any length fields or extending the header slice.
        let anchor = unsafe { slice::from_raw_parts(ptr, 5) };
        if anchor != b"_SM3_" {
            return None;
        }
        // SAFETY: Anchor `_SM3_` matched, so the fixed 24-byte SMBIOS 3.0 entry point header
        // is present in readable firmware memory.
        let header_probe = unsafe { slice::from_raw_parts(ptr, 24) };
        let ep_len = usize::from(header_probe[6]);
        if !(24..=64).contains(&ep_len) {
            return None;
        }
        // SAFETY: `_SM3_` anchor verified and `ep_len` is bounded within `[24, 64]`.
        let ep_bytes = unsafe { slice::from_raw_parts(ptr, ep_len) };
        let ep = parse_entry_point_30(ep_bytes).ok()?;
        Some(read_smbios_table(ep))
    }

    fn read_smbios21(ptr: *const u8) -> Option<(Option<SmbiosSpecVersion>, SmbiosSystemInfo)> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: Non-null UEFI configuration table entry for SMBIOS_GUID; inspect the 4-byte
        // anchor before trusting any length fields or extending the header slice.
        let anchor = unsafe { slice::from_raw_parts(ptr, 4) };
        if anchor != b"_SM_" {
            return None;
        }
        // SAFETY: Anchor `_SM_` matched, so the fixed 31-byte SMBIOS 2.1 entry point header
        // is present in readable firmware memory.
        let header_probe = unsafe { slice::from_raw_parts(ptr, 31) };
        if &header_probe[16..21] != b"_DMI_" {
            return None;
        }
        let ep_len = usize::from(header_probe[5]);
        if !(31..=64).contains(&ep_len) {
            return None;
        }
        // SAFETY: `_SM_` and `_DMI_` anchors verified and `ep_len` is bounded within `[31, 64]`.
        let ep_bytes = unsafe { slice::from_raw_parts(ptr, ep_len) };
        let ep = parse_entry_point_21(ep_bytes).ok()?;
        Some(read_smbios_table(ep))
    }

    fn map_pixel_format(info: &uefi::proto::console::gop::ModeInfo) -> GopPixelFormat {
        match info.pixel_format() {
            PixelFormat::Rgb => GopPixelFormat::Rgb,
            PixelFormat::Bgr => GopPixelFormat::Bgr,
            PixelFormat::Bitmask => {
                if let Some(mask) = info.pixel_bitmask() {
                    GopPixelFormat::Bitmask {
                        red: mask.red,
                        green: mask.green,
                        blue: mask.blue,
                        reserved: mask.reserved,
                    }
                } else {
                    GopPixelFormat::Bitmask {
                        red: 0,
                        green: 0,
                        blue: 0,
                        reserved: 0,
                    }
                }
            }
            PixelFormat::BltOnly => GopPixelFormat::BltOnly,
        }
    }

    fn probe_edid(handle: Handle) -> Option<EdidSummary> {
        if let Ok(active) = open_protocol_get::<EdidActive>(handle)
            && let Some(raw) = active.edid()
            && let Some(parsed) = parse_edid(raw)
        {
            return Some(parsed);
        }
        if let Ok(discovered) = open_protocol_get::<EdidDiscovered>(handle)
            && let Some(raw) = discovered.edid()
            && let Some(parsed) = parse_edid(raw)
        {
            return Some(parsed);
        }
        None
    }

    fn probe_gop_displays() -> (Vec<Handle>, Vec<GopDisplayReport>) {
        let handles = boot::find_handles::<GraphicsOutput>().unwrap_or_default();
        let mut active_handles = Vec::new();
        let mut reports = Vec::new();

        for (idx, handle) in handles.into_iter().enumerate() {
            let Ok(mut gop) = open_protocol_get::<GraphicsOutput>(handle) else {
                continue;
            };
            let current = gop.current_mode_info();
            let (cur_w, cur_h) = current.resolution();
            let cur_stride = current.stride();
            let cur_fmt = map_pixel_format(&current);
            let fb_size = if cur_fmt == GopPixelFormat::BltOnly {
                0
            } else {
                gop.frame_buffer().size()
            };

            let mut active_index = 0u32;
            let mut modes = Vec::new();
            for (mode_idx, mode) in gop.modes().enumerate() {
                let info = mode.info();
                let (mw, mh) = info.resolution();
                let m_stride = info.stride();
                let m_fmt = map_pixel_format(info);
                let is_active =
                    mw == cur_w && mh == cur_h && m_stride == cur_stride && m_fmt == cur_fmt;
                if is_active {
                    active_index = mode_idx as u32;
                }
                modes.push(GopModeSummary {
                    index: mode_idx as u32,
                    width: mw,
                    height: mh,
                    stride: m_stride,
                    pixel_format: m_fmt,
                    is_active,
                });
            }

            let active_mode = GopModeSummary {
                index: active_index,
                width: cur_w,
                height: cur_h,
                stride: cur_stride,
                pixel_format: cur_fmt,
                is_active: true,
            };

            active_handles.push(handle);
            reports.push(GopDisplayReport {
                handle_index: idx,
                device_path: device_path_text(handle),
                active_mode,
                framebuffer_size: fb_size,
                modes,
                edid: probe_edid(handle),
            });
        }

        (active_handles, reports)
    }

    #[cfg_attr(feature = "smoke-shutdown", allow(dead_code))]
    struct InputHandles {
        con_in_ptr: *mut core::ffi::c_void,
        input: Vec<(usize, Handle)>,
        input_ex: Vec<(usize, Handle)>,
        pointer: Vec<(usize, Handle)>,
        abs_pointer: Vec<(usize, Handle)>,
    }

    fn con_in_handle_ptr() -> *mut core::ffi::c_void {
        if let Some(st) = uefi::table::system_table_raw() {
            // SAFETY: System table pointer is valid while boot services are active.
            unsafe { st.as_ref().stdin_handle }
        } else {
            core::ptr::null_mut()
        }
    }

    fn probe_input_inventory() -> (InputHandles, InputDeviceInventory) {
        let con_in_ptr = con_in_handle_ptr();
        let raw_input = boot::find_handles::<Input>().unwrap_or_default();
        let raw_input_ex = boot::find_handles::<InputEx>().unwrap_or_default();
        let raw_pointer = boot::find_handles::<Pointer>().unwrap_or_default();
        let raw_abs = boot::find_handles::<AbsolutePointer>().unwrap_or_default();

        let mut details = Vec::new();
        let mut input = Vec::new();
        let mut input_ex = Vec::new();
        let mut pointer = Vec::new();
        let mut abs_pointer = Vec::new();

        for (idx, handle) in raw_input.into_iter().enumerate() {
            let is_con = handle.as_ptr() == con_in_ptr;
            let dp = device_path_text(handle).unwrap_or_else(|| String::from("<no-path>"));
            details.push(format!(
                "SimpleTextInput #{idx:02}{} path={dp}",
                if is_con { " [ConIn]" } else { "" }
            ));
            input.push((idx, handle));
        }

        for (idx, handle) in raw_input_ex.into_iter().enumerate() {
            let is_con = handle.as_ptr() == con_in_ptr;
            let dp = device_path_text(handle).unwrap_or_else(|| String::from("<no-path>"));
            details.push(format!(
                "SimpleTextInputEx #{idx:02}{} path={dp}",
                if is_con { " [ConIn]" } else { "" }
            ));
            input_ex.push((idx, handle));
        }

        for (idx, handle) in raw_pointer.into_iter().enumerate() {
            let dp = device_path_text(handle).unwrap_or_else(|| String::from("<no-path>"));
            if let Ok(proto) = open_protocol_get::<Pointer>(handle) {
                let mode = *proto.mode();
                let res_x = mode.resolution_x;
                let res_y = mode.resolution_y;
                let res_z = mode.resolution_z;
                let has_l = bool::from(mode.left_button);
                let has_r = bool::from(mode.right_button);
                details.push(format!(
                    "SimplePointer #{idx:02} res=({res_x},{res_y},{res_z}) btn=(L:{has_l},R:{has_r}) path={dp}"
                ));
            } else {
                details.push(format!("SimplePointer #{idx:02} path={dp}"));
            }
            pointer.push((idx, handle));
        }

        for (idx, handle) in raw_abs.into_iter().enumerate() {
            let dp = device_path_text(handle).unwrap_or_else(|| String::from("<no-path>"));
            if let Ok(proto) = open_protocol_get::<AbsolutePointer>(handle) {
                let mode = *proto.mode();
                let min_x = mode.absolute_min_x;
                let max_x = mode.absolute_max_x;
                let min_y = mode.absolute_min_y;
                let max_y = mode.absolute_max_y;
                let attrs = mode.attributes.bits();
                details.push(format!(
                    "AbsolutePointer #{idx:02} x={min_x}..{max_x} y={min_y}..{max_y} attrs=0x{attrs:X} path={dp}"
                ));
            } else {
                details.push(format!("AbsolutePointer #{idx:02} path={dp}"));
            }
            abs_pointer.push((idx, handle));
        }

        let inventory = InputDeviceInventory {
            simple_text_input_handles: input.len(),
            simple_text_input_ex_handles: input_ex.len(),
            simple_pointer_handles: pointer.len(),
            absolute_pointer_handles: abs_pointer.len(),
            details,
        };
        let handles = InputHandles {
            con_in_ptr,
            input,
            input_ex,
            pointer,
            abs_pointer,
        };
        (handles, inventory)
    }

    fn probe_usb_interfaces() -> Vec<UsbInterfaceInfo> {
        let handles = boot::find_handles::<UsbIo>().unwrap_or_default();
        let mut out = Vec::new();

        for (idx, handle) in handles.into_iter().enumerate() {
            let Ok(mut usb) = open_protocol_get::<UsbIo>(handle) else {
                continue;
            };
            let Ok(dev) = usb.device_descriptor() else {
                continue;
            };
            let Ok(iface) = usb.interface_descriptor() else {
                continue;
            };

            // Copy fields from `#[repr(C, packed)]` USB descriptors before formatting or borrowing.
            let vendor_id = dev.id_vendor;
            let product_id = dev.id_product;
            let bcd_device = dev.bcd_device;
            let device_class = dev.device_class;
            let str_manufacturer = dev.str_manufacturer;
            let str_product = dev.str_product;

            let interface_number = iface.interface_number;
            let interface_class = iface.interface_class;
            let interface_subclass = iface.interface_subclass;
            let interface_protocol = iface.interface_protocol;
            let num_endpoints = iface.num_endpoints;

            let mut endpoints = Vec::new();
            for ep_idx in 0..num_endpoints {
                if let Ok(ep) = usb.endpoint_descriptor(ep_idx) {
                    let address = ep.endpoint_address;
                    let attributes = ep.attributes;
                    let max_packet_size = ep.max_packet_size;
                    let interval = ep.interval;
                    endpoints.push(UsbEndpointInfo {
                        address,
                        attributes,
                        max_packet_size,
                        interval,
                    });
                }
            }

            let lang_id = usb
                .supported_languages()
                .ok()
                .and_then(|langs| langs.first().copied());
            let manufacturer =
                lang_id.and_then(|lang| read_usb_string(&mut usb, lang, str_manufacturer));
            let product = lang_id.and_then(|lang| read_usb_string(&mut usb, lang, str_product));

            out.push(UsbInterfaceInfo {
                handle_index: idx,
                vendor_id,
                product_id,
                bcd_device,
                device_class,
                interface_number,
                interface_class,
                interface_subclass,
                interface_protocol,
                num_endpoints,
                manufacturer,
                product,
                device_path: device_path_text(handle),
                endpoints,
            });
        }

        out
    }

    fn read_usb_string(usb: &mut UsbIo, lang_id: u16, string_id: u8) -> Option<String> {
        if string_id == 0 {
            return None;
        }
        let pool_str = usb.string_descriptor(lang_id, string_id).ok()?;
        let text = format!("{}", &*pool_str);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(String::from(trimmed))
        }
    }

    fn render_displays(
        targets: &[DisplayRenderTarget],
        event_lines: &[String],
        verify_corners: bool,
        blt_scratch: &mut Vec<BltPixel>,
    ) -> Vec<String> {
        let mut logs = Vec::new();
        for target in targets {
            let Ok(mut gop) = open_protocol_get::<GraphicsOutput>(target.handle) else {
                continue;
            };
            let info = gop.current_mode_info();
            let (width, height) = info.resolution();
            if width == 0 || height == 0 {
                continue;
            }
            let canvas =
                render_orientation_pattern(width, height, &target.summary_lines, event_lines);
            let method = present_canvas(&mut gop, &canvas, blt_scratch);
            if verify_corners {
                let verified = verify_rendered_corners(&mut gop, width, height);
                match verified {
                    Some((ok, tl, tr, bl, br)) => logs.push(format!(
                        "[GOP_DRAW] display #{:02}: rendered {width}x{height} via {method} corners_verified={ok} (TL=#{:02X}{:02X}{:02X} TR=#{:02X}{:02X}{:02X} BL=#{:02X}{:02X}{:02X} BR=#{:02X}{:02X}{:02X})",
                        target.display_index,
                        tl.r,
                        tl.g,
                        tl.b,
                        tr.r,
                        tr.g,
                        tr.b,
                        bl.r,
                        bl.g,
                        bl.b,
                        br.r,
                        br.g,
                        br.b
                    )),
                    None => logs.push(format!(
                        "[GOP_DRAW] display #{:02}: rendered {width}x{height} via {method} corners_verified=unavailable",
                        target.display_index
                    )),
                }
            }
        }
        logs
    }

    fn present_canvas(
        gop: &mut GraphicsOutput,
        canvas: &Canvas,
        blt_scratch: &mut Vec<BltPixel>,
    ) -> &'static str {
        let width = canvas.width();
        let height = canvas.height();
        blt_scratch.clear();
        blt_scratch.reserve(canvas.pixels().len().saturating_sub(blt_scratch.capacity()));
        blt_scratch.extend(canvas.pixels().iter().map(|c| BltPixel::new(c.r, c.g, c.b)));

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
        let fmt = map_pixel_format(&info);
        if fmt == GopPixelFormat::BltOnly {
            return "blt-failed";
        }

        let stride = info.stride();
        let mut fb = gop.frame_buffer();
        if fb.as_mut_ptr().is_null() {
            return "framebuffer-null";
        }
        let fb_size = fb.size();
        for y in 0..height {
            for x in 0..width {
                let Some(color) = canvas.pixel_at(x, y) else {
                    continue;
                };
                let Some(word) = encode_pixel(color, fmt) else {
                    continue;
                };
                let Some(byte_offset) = y
                    .checked_mul(stride)
                    .and_then(|row| row.checked_add(x))
                    .and_then(|px| px.checked_mul(4))
                else {
                    continue;
                };
                let Some(end_offset) = byte_offset.checked_add(4) else {
                    continue;
                };
                if end_offset <= fb_size {
                    // SAFETY: `fb.as_mut_ptr()` was checked non-null, `[u8; 4]` has 1-byte
                    // alignment so unaligned base addresses cannot cause UB, and
                    // `byte_offset..end_offset` is bounds-checked within `fb_size`.
                    unsafe { fb.write_value::<[u8; 4]>(byte_offset, word.to_le_bytes()) };
                }
            }
        }
        "framebuffer"
    }

    fn verify_rendered_corners(
        gop: &mut GraphicsOutput,
        width: usize,
        height: usize,
    ) -> Option<(bool, Rgb, Rgb, Rgb, Rgb)> {
        let pts = corner_sample_points(width, height);
        let tl = sample_gop_pixel(gop, pts.tl)?;
        let tr = sample_gop_pixel(gop, pts.tr)?;
        let bl = sample_gop_pixel(gop, pts.bl)?;
        let br = sample_gop_pixel(gop, pts.br)?;
        Some((verify_corner_markers(tl, tr, bl, br), tl, tr, bl, br))
    }

    fn sample_gop_pixel(gop: &mut GraphicsOutput, coord: (usize, usize)) -> Option<Rgb> {
        let mut px = [BltPixel::new(0, 0, 0)];
        gop.blt(BltOp::VideoToBltBuffer {
            buffer: &mut px,
            src: coord,
            dest: BltRegion::Full,
            dims: (1, 1),
        })
        .ok()?;
        Some(Rgb::new(px[0].red, px[0].green, px[0].blue))
    }

    #[cfg(not(feature = "smoke-shutdown"))]
    fn emit_post_draw_logs(logs: &[String], headless: bool) {
        if headless {
            for line in logs {
                uefi::println!("{line}");
            }
            return;
        }
        for line in logs {
            write_serial_line(line);
        }
    }

    #[cfg(not(feature = "smoke-shutdown"))]
    fn write_serial_line(line: &str) {
        let Ok(handles) = boot::find_handles::<Serial>() else {
            return;
        };
        if let Some(&handle) = handles.first()
            && let Ok(mut serial) = open_protocol_get::<Serial>(handle)
        {
            let _ = writeln!(serial, "{line}\r");
        }
    }

    #[cfg(not(feature = "smoke-shutdown"))]
    fn map_uefi_key(key: Key) -> KeyCode {
        match key {
            Key::Printable(ch) => KeyCode::Printable(u16::from(ch)),
            Key::Special(scan) => KeyCode::Special(scan.0),
        }
    }

    #[cfg(not(feature = "smoke-shutdown"))]
    fn run_interactive_loop(
        render_targets: &[DisplayRenderTarget],
        input_handles: &InputHandles,
        mut event_ring: EventRing,
        mut blt_scratch: Vec<BltPixel>,
    ) -> Status {
        let headless = render_targets.is_empty();
        if headless {
            uefi::println!("Interactive probe active (press ESC or Q to exit cleanly).");
        } else {
            write_serial_line("Interactive probe active (press ESC or Q to exit cleanly).");
        }

        loop {
            let mut batch = Vec::new();
            poll_input_events(input_handles, &mut batch);

            if !batch.is_empty() {
                let mut should_exit = false;
                for event in &batch {
                    let line = format_input_event(event);
                    event_ring.push(line.clone());
                    let tagged = format!("[EVENT] {line}");
                    if headless {
                        uefi::println!("{tagged}");
                    } else {
                        write_serial_line(&tagged);
                    }
                    if is_exit_event(event) {
                        should_exit = true;
                    }
                }

                if !headless {
                    let _ = render_displays(
                        render_targets,
                        event_ring.lines(),
                        false,
                        &mut blt_scratch,
                    );
                }

                if should_exit {
                    let msg = "Exiting uefi-probe cleanly to UEFI firmware (Status::SUCCESS).";
                    if headless {
                        uefi::println!("{msg}");
                    } else {
                        write_serial_line(msg);
                    }
                    return Status::SUCCESS;
                }
            }

            boot::stall(Duration::from_millis(16));
        }
    }

    #[cfg(not(feature = "smoke-shutdown"))]
    fn poll_input_events(handles: &InputHandles, out: &mut Vec<ProbeInputEvent>) {
        // 1. Poll non-ConIn InputEx handles first for exact device attribution (bounded per tick).
        for &(idx, handle) in &handles.input_ex {
            if handle.as_ptr() == handles.con_in_ptr {
                continue;
            }
            if let Ok(mut ex) = open_protocol_get::<InputEx>(handle) {
                for _ in 0..MAX_KEY_EVENTS_PER_TICK {
                    let Ok(Some(data)) = ex.read_key() else {
                        break;
                    };
                    out.push(ProbeInputEvent::SimpleTextInputEx {
                        handle_index: idx,
                        is_con_in: false,
                        key: map_uefi_key(data.key),
                        shift_state: data.key_state.key_shift_state.map(|s| s.bits()),
                        toggle_state: data.key_state.key_toggle_state.map(|t| t.bits()),
                    });
                }
            }
        }

        // 2. Poll non-ConIn SimpleTextInput handles that do not expose InputEx (bounded per tick).
        for &(idx, handle) in &handles.input {
            if handle.as_ptr() == handles.con_in_ptr
                || handles.input_ex.iter().any(|&(_, h)| h == handle)
            {
                continue;
            }
            if let Ok(mut inp) = open_protocol_get::<Input>(handle) {
                for _ in 0..MAX_KEY_EVENTS_PER_TICK {
                    let Ok(Some(key)) = inp.read_key() else {
                        break;
                    };
                    out.push(ProbeInputEvent::SimpleTextInput {
                        handle_index: idx,
                        is_con_in: false,
                        key: map_uefi_key(key),
                    });
                }
            }
        }

        // 3. Poll ConIn catch-all (preferring InputEx if present on ConIn handle, bounded per tick).
        let mut polled_con_in_ex = false;
        for &(idx, handle) in &handles.input_ex {
            if handle.as_ptr() != handles.con_in_ptr {
                continue;
            }
            polled_con_in_ex = true;
            if let Ok(mut ex) = open_protocol_get::<InputEx>(handle) {
                for _ in 0..MAX_KEY_EVENTS_PER_TICK {
                    let Ok(Some(data)) = ex.read_key() else {
                        break;
                    };
                    out.push(ProbeInputEvent::SimpleTextInputEx {
                        handle_index: idx,
                        is_con_in: true,
                        key: map_uefi_key(data.key),
                        shift_state: data.key_state.key_shift_state.map(|s| s.bits()),
                        toggle_state: data.key_state.key_toggle_state.map(|t| t.bits()),
                    });
                }
            }
        }
        if !polled_con_in_ex {
            system::with_stdin(|stdin| {
                for _ in 0..MAX_KEY_EVENTS_PER_TICK {
                    let Ok(Some(key)) = stdin.read_key() else {
                        break;
                    };
                    out.push(ProbeInputEvent::SimpleTextInput {
                        handle_index: 0,
                        is_con_in: true,
                        key: map_uefi_key(key),
                    });
                }
            });
        }

        // 4. Poll all SimplePointer handles (single bounded read per tick to prevent hangs/OOM).
        for &(idx, handle) in &handles.pointer {
            if let Ok(mut ptr) = open_protocol_get::<Pointer>(handle)
                && let Ok(Some(state)) = ptr.read_state()
            {
                out.push(ProbeInputEvent::SimplePointer {
                    handle_index: idx,
                    dx: state.relative_movement_x,
                    dy: state.relative_movement_y,
                    dz: state.relative_movement_z,
                    left: bool::from(state.left_button),
                    right: bool::from(state.right_button),
                });
            }
        }

        // 5. Poll all AbsolutePointer handles (single bounded read per tick to prevent hangs/OOM).
        for &(idx, handle) in &handles.abs_pointer {
            if let Ok(mut abs) = open_protocol_get::<AbsolutePointer>(handle) {
                let mode = *abs.mode();
                let min_x = mode.absolute_min_x;
                let max_x = mode.absolute_max_x;
                let min_y = mode.absolute_min_y;
                let max_y = mode.absolute_max_y;
                if let Ok(Some(state)) = abs.read_state() {
                    out.push(ProbeInputEvent::AbsolutePointer {
                        handle_index: idx,
                        x: state.current_x,
                        y: state.current_y,
                        z: state.current_z,
                        min_x,
                        max_x,
                        min_y,
                        max_y,
                        active_buttons: state.active_buttons,
                    });
                }
            }
        }
    }
}

#[cfg(not(target_os = "uefi"))]
fn main() {
    eprintln!("uefi-probe must be built for x86_64-unknown-uefi and executed in UEFI firmware.");
}
