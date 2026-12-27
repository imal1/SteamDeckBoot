use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use boot_config::{VERSION, component_banner};

use crate::edid::EdidSummary;
use crate::orientation::GopModeSummary;
use crate::smbios::{SmbiosSpecVersion, SmbiosSystemInfo, classify_hardware_profile};
use crate::usb::{
    UsbInterfaceInfo, classify_usb_interface, format_usb_endpoints, format_usb_interface_line,
    is_hid_interface, is_valve_device,
};

/// Collected GOP display metadata for a single `EFI_GRAPHICS_OUTPUT_PROTOCOL` handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GopDisplayReport {
    pub handle_index: usize,
    pub device_path: Option<String>,
    pub active_mode: GopModeSummary,
    pub framebuffer_size: usize,
    pub modes: Vec<GopModeSummary>,
    pub edid: Option<EdidSummary>,
}

/// Summary of discovered firmware-native input protocol handles.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputDeviceInventory {
    pub simple_text_input_handles: usize,
    pub simple_text_input_ex_handles: usize,
    pub simple_pointer_handles: usize,
    pub absolute_pointer_handles: usize,
    pub details: Vec<String>,
}

/// Complete read-only hardware probe snapshot gathered at UEFI boot time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProbeReport {
    pub smbios_spec: Option<SmbiosSpecVersion>,
    pub smbios: SmbiosSystemInfo,
    pub displays: Vec<GopDisplayReport>,
    pub input: InputDeviceInventory,
    pub usb_interfaces: Vec<UsbInterfaceInfo>,
}

/// Formats the full multi-section diagnostic report for UEFI ConOut / COM1 serial logs.
#[must_use]
pub fn format_serial_report(report: &ProbeReport) -> String {
    let mut out = String::new();
    let banner = component_banner("uefi-probe", VERSION);
    let _ = writeln!(out, "{banner}");
    let _ = writeln!(
        out,
        "MODE: READ-ONLY (zero NVRAM writes, zero BootOrder changes, zero ESP writes)"
    );

    // [SMBIOS]
    let profile = classify_hardware_profile(&report.smbios);
    match report.smbios_spec {
        Some(SmbiosSpecVersion::V30 {
            major,
            minor,
            docrev,
        }) => {
            let _ = writeln!(out, "[SMBIOS] spec=3.0 ({major}.{minor}.{docrev})");
        }
        Some(SmbiosSpecVersion::V21 { major, minor }) => {
            let _ = writeln!(out, "[SMBIOS] spec=2.1 ({major}.{minor})");
        }
        None => {
            let _ = writeln!(out, "[SMBIOS] table unavailable");
        }
    }
    let _ = writeln!(
        out,
        "  manufacturer={} | product={} | version={}",
        report.smbios.manufacturer.as_deref().unwrap_or("<none>"),
        report.smbios.product_name.as_deref().unwrap_or("<none>"),
        report.smbios.version.as_deref().unwrap_or("<none>"),
    );
    if report.smbios.board_manufacturer.is_some() || report.smbios.board_product.is_some() {
        let _ = writeln!(
            out,
            "  board_manufacturer={} | board_product={}",
            report
                .smbios
                .board_manufacturer
                .as_deref()
                .unwrap_or("<none>"),
            report.smbios.board_product.as_deref().unwrap_or("<none>"),
        );
    }
    let _ = writeln!(out, "  profile_hint={}", profile.as_str());

    // [GOP]
    let _ = writeln!(out, "[GOP] displays={}", report.displays.len());
    for disp in &report.displays {
        let act = disp.active_mode;
        let _ = write!(
            out,
            "  display #{:02}: active={}x{} stride={} fmt={} fb_bytes={} modes={}",
            disp.handle_index,
            act.width,
            act.height,
            act.stride,
            act.pixel_format.short_name(),
            disp.framebuffer_size,
            disp.modes.len()
        );
        if let Some(edid) = disp.edid {
            let _ = write!(
                out,
                " EDID={}:{:04X}",
                edid.manufacturer_str(),
                edid.product_code
            );
            if let Some((pw, ph)) = edid.preferred_resolution {
                let _ = write!(out, "({pw}x{ph})");
            }
        }
        let _ = writeln!(out);
        if let Some(dp) = &disp.device_path {
            let _ = writeln!(out, "    path={dp}");
        }
        for m in &disp.modes {
            let marker = if m.is_active { "*" } else { " " };
            let _ = writeln!(
                out,
                "   {marker} mode {:02}: {}x{} stride={} fmt={}",
                m.index,
                m.width,
                m.height,
                m.stride,
                m.pixel_format.short_name()
            );
        }
    }

    // [INPUT]
    let _ = writeln!(
        out,
        "[INPUT] Input={} InputEx={} Pointer={} AbsPointer={}",
        report.input.simple_text_input_handles,
        report.input.simple_text_input_ex_handles,
        report.input.simple_pointer_handles,
        report.input.absolute_pointer_handles,
    );
    for detail in &report.input.details {
        let _ = writeln!(out, "  {detail}");
    }

    // [USB]
    let valve_count = report
        .usb_interfaces
        .iter()
        .filter(|u| is_valve_device(u.vendor_id))
        .count();
    let hid_count = report
        .usb_interfaces
        .iter()
        .filter(|u| is_hid_interface(u.interface_class))
        .count();
    let _ = writeln!(
        out,
        "[USB] interfaces={} valve_interfaces={} hid_interfaces={}",
        report.usb_interfaces.len(),
        valve_count,
        hid_count
    );
    for iface in &report.usb_interfaces {
        let _ = writeln!(out, "  {}", format_usb_interface_line(iface));
        if let Some(dp) = &iface.device_path {
            let _ = writeln!(out, "      path={dp}");
        }
    }

    out
}

/// Formats compact summary lines for the on-screen GOP diagnostic center panel
/// targeting the primary display (`#00`).
#[must_use]
pub fn format_screen_summary_lines(report: &ProbeReport) -> Vec<String> {
    format_screen_summary_lines_for_display(report, 0)
}

/// Formats summary lines for a specific display index (`0..report.displays.len()`),
/// including its active mode, EDID, full wrapped GOP mode list, and compact USB
/// endpoint descriptors.
#[must_use]
pub fn format_screen_summary_lines_for_display(
    report: &ProbeReport,
    display_index: usize,
) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(format!(
        "{} | READ-ONLY (0 NVRAM / 0 ESP writes)",
        component_banner("uefi-probe", VERSION)
    ));

    let mfg = report.smbios.manufacturer.as_deref().unwrap_or("<none>");
    let prod = report.smbios.product_name.as_deref().unwrap_or("<none>");
    let ver = report.smbios.version.as_deref().unwrap_or("-");
    let profile = classify_hardware_profile(&report.smbios).as_str();
    lines.push(format!("SMBIOS: {mfg} / {prod} (ver {ver}) [{profile}]"));

    let selected_display = report
        .displays
        .get(display_index)
        .map(|disp| (display_index, disp))
        .or_else(|| report.displays.first().map(|disp| (0, disp)));

    if let Some((pos, disp)) = selected_display {
        let act = disp.active_mode;
        let mut gop_line = format!(
            "GOP #{:02} ({}/{}) ACTIVE {}x{} stride={} fmt={}",
            disp.handle_index,
            pos + 1,
            report.displays.len(),
            act.width,
            act.height,
            act.stride,
            act.pixel_format.short_name()
        );
        if let Some(edid) = disp.edid {
            let _ = write!(
                gop_line,
                " EDID={}:{:04X}",
                edid.manufacturer_str(),
                edid.product_code
            );
            if let Some((pw, ph)) = edid.preferred_resolution {
                let _ = write!(gop_line, "({pw}x{ph})");
            }
        }
        lines.push(gop_line);

        // Pack all GOP modes cleanly across wrapped lines without truncating modes.
        let mut mode_line = String::from("GOP Modes:");
        for m in &disp.modes {
            let star = if m.is_active { "*" } else { "" };
            let entry = format!(" {}{}:{}x{}", star, m.index, m.width, m.height);
            if mode_line.len() > 10 && mode_line.len() + entry.len() > 74 {
                lines.push(mode_line);
                mode_line = String::from("          ");
            }
            mode_line.push_str(&entry);
        }
        lines.push(mode_line);
    } else {
        lines.push(String::from("GOP: no active display handles"));
    }

    lines.push(format!(
        "INPUT: SimpleText={} Ex={} Pointer={} AbsTouch={}",
        report.input.simple_text_input_handles,
        report.input.simple_text_input_ex_handles,
        report.input.simple_pointer_handles,
        report.input.absolute_pointer_handles,
    ));

    let valve_cnt = report
        .usb_interfaces
        .iter()
        .filter(|u| is_valve_device(u.vendor_id))
        .count();
    let hid_cnt = report
        .usb_interfaces
        .iter()
        .filter(|u| is_hid_interface(u.interface_class))
        .count();
    lines.push(format!(
        "USB: {} ifaces (Valve 28DE={} | HID={})",
        report.usb_interfaces.len(),
        valve_cnt,
        hid_cnt
    ));

    // Prioritize Valve & HID interfaces on screen so the controller is always visible.
    let mut prioritized: Vec<&UsbInterfaceInfo> = report
        .usb_interfaces
        .iter()
        .filter(|u| is_valve_device(u.vendor_id) || is_hid_interface(u.interface_class))
        .collect();
    if prioritized.is_empty() {
        prioritized.extend(report.usb_interfaces.iter());
    }
    for iface in prioritized.into_iter().take(6) {
        let tag = classify_usb_interface(iface).label();
        let endpoints = format_usb_endpoints(&iface.endpoints);
        let name = iface
            .product
            .as_deref()
            .or(iface.manufacturer.as_deref())
            .unwrap_or("");
        let mut usb_line = format!(
            "  [{tag}] {:04X}:{:04X} if={} {:02X}/{:02X}/{:02X}",
            iface.vendor_id,
            iface.product_id,
            iface.interface_number,
            iface.interface_class,
            iface.interface_subclass,
            iface.interface_protocol,
        );
        if !endpoints.is_empty() {
            usb_line.push(' ');
            usb_line.push_str(&endpoints);
        }
        if !name.is_empty() {
            usb_line.push(' ');
            usb_line.push_str(name);
        }
        lines.push(usb_line);
    }

    lines
}
