use uefi_probe::edid::EdidSummary;
use uefi_probe::orientation::{GopModeSummary, GopPixelFormat};
use uefi_probe::report::{
    GopDisplayReport, InputDeviceInventory, ProbeReport, format_screen_summary_lines,
    format_screen_summary_lines_for_display, format_serial_report,
};
use uefi_probe::smbios::{SmbiosSpecVersion, SmbiosSystemInfo};
use uefi_probe::usb::{UsbEndpointInfo, UsbInterfaceInfo};

#[test]
fn formats_complete_structured_serial_and_screen_reports() {
    let report = ProbeReport {
        smbios_spec: Some(SmbiosSpecVersion::V30 {
            major: 3,
            minor: 5,
            docrev: 0,
        }),
        smbios: SmbiosSystemInfo {
            manufacturer: Some(String::from("Valve")),
            product_name: Some(String::from("Galileo")),
            version: Some(String::from("1")),
            board_manufacturer: Some(String::from("Valve")),
            board_product: Some(String::from("Galileo")),
        },
        displays: vec![GopDisplayReport {
            handle_index: 0,
            device_path: Some(String::from("PciRoot(0x0)/Pci(0x1,0x0)")),
            active_mode: GopModeSummary {
                index: 0,
                width: 800,
                height: 1280,
                stride: 832,
                pixel_format: GopPixelFormat::Bgr,
                is_active: true,
            },
            framebuffer_size: 832 * 1280 * 4,
            modes: vec![
                GopModeSummary {
                    index: 0,
                    width: 800,
                    height: 1280,
                    stride: 832,
                    pixel_format: GopPixelFormat::Bgr,
                    is_active: true,
                },
                GopModeSummary {
                    index: 1,
                    width: 640,
                    height: 480,
                    stride: 640,
                    pixel_format: GopPixelFormat::Bgr,
                    is_active: false,
                },
            ],
            edid: Some(EdidSummary {
                manufacturer_id: *b"SDC",
                product_code: 0x4168,
                preferred_resolution: Some((800, 1280)),
                raw_len: 128,
            }),
        }],
        input: InputDeviceInventory {
            simple_text_input_handles: 2,
            simple_text_input_ex_handles: 2,
            simple_pointer_handles: 1,
            absolute_pointer_handles: 1,
            details: vec![String::from("AbsPointer #00 range=0..800 x 0..1280")],
        },
        usb_interfaces: vec![UsbInterfaceInfo {
            handle_index: 0,
            vendor_id: 0x28DE,
            product_id: 0x1205,
            bcd_device: 0x0100,
            device_class: 0,
            interface_number: 2,
            interface_class: 0x03,
            interface_subclass: 0x00,
            interface_protocol: 0x00,
            num_endpoints: 1,
            manufacturer: Some(String::from("Valve Software")),
            product: Some(String::from("Steam Deck Controller")),
            device_path: None,
            endpoints: vec![UsbEndpointInfo {
                address: 0x81,
                attributes: 0x03,
                max_packet_size: 64,
                interval: 4,
            }],
        }],
    };

    let serial = format_serial_report(&report);
    assert!(serial.contains("DeckBoot v0.1.0 [uefi-probe]"));
    assert!(serial.contains("READ-ONLY"));
    assert!(serial.contains("[SMBIOS]"));
    assert!(serial.contains("Valve"));
    assert!(serial.contains("Galileo"));
    assert!(serial.contains("Steam Deck OLED (Galileo)"));
    assert!(serial.contains("[GOP]"));
    assert!(serial.contains("800x1280"));
    assert!(serial.contains("stride=832"));
    assert!(serial.contains("EDID=SDC:4168"));
    assert!(serial.contains("[INPUT]"));
    assert!(serial.contains("Input=2 InputEx=2 Pointer=1 AbsPointer=1"));
    assert!(serial.contains("[USB]"));
    assert!(serial.contains("28DE:1205"));
    assert!(serial.contains("VALVE-CTRL"));

    let screen = format_screen_summary_lines(&report);
    assert!(
        screen
            .iter()
            .any(|l| l.contains("DeckBoot v0.1.0 [uefi-probe]"))
    );
    assert!(screen.iter().any(|l| l.contains("Valve / Galileo")));
    assert!(screen.iter().any(|l| l.contains("800x1280")));
    assert!(screen.iter().any(|l| l.contains("28DE:1205")));
}

#[test]
fn handles_empty_headless_probe_report_gracefully() {
    let empty = ProbeReport::default();
    let serial = format_serial_report(&empty);
    assert!(serial.contains("[SMBIOS]"));
    assert!(serial.contains("unavailable"));
    assert!(serial.contains("[GOP] displays=0"));
    assert!(serial.contains("[USB] interfaces=0"));
}

#[test]
fn formats_per_display_screen_summary_full_gop_modes_and_usb_endpoints() {
    let modes_30: Vec<GopModeSummary> = (0u32..30)
        .map(|i| GopModeSummary {
            index: i,
            width: 640 + (i as usize) * 64,
            height: 480 + (i as usize) * 32,
            stride: 640 + (i as usize) * 64,
            pixel_format: GopPixelFormat::Bgr,
            is_active: i == 0,
        })
        .collect();

    let report = ProbeReport {
        smbios_spec: Some(SmbiosSpecVersion::V30 {
            major: 3,
            minor: 5,
            docrev: 0,
        }),
        smbios: SmbiosSystemInfo {
            manufacturer: Some(String::from("Valve")),
            product_name: Some(String::from("Galileo")),
            version: Some(String::from("1")),
            board_manufacturer: None,
            board_product: None,
        },
        displays: vec![
            GopDisplayReport {
                handle_index: 0,
                device_path: Some(String::from("PciRoot(0x0)/Pci(0x1,0x0)")),
                active_mode: modes_30[0],
                framebuffer_size: 640 * 480 * 4,
                modes: modes_30,
                edid: Some(EdidSummary {
                    manufacturer_id: *b"SDC",
                    product_code: 0x4168,
                    preferred_resolution: Some((800, 1280)),
                    raw_len: 128,
                }),
            },
            GopDisplayReport {
                handle_index: 1,
                device_path: Some(String::from("PciRoot(0x0)/Pci(0x2,0x0)")),
                active_mode: GopModeSummary {
                    index: 0,
                    width: 1920,
                    height: 1080,
                    stride: 1920,
                    pixel_format: GopPixelFormat::Bgr,
                    is_active: true,
                },
                framebuffer_size: 1920 * 1080 * 4,
                modes: vec![
                    GopModeSummary {
                        index: 0,
                        width: 1920,
                        height: 1080,
                        stride: 1920,
                        pixel_format: GopPixelFormat::Bgr,
                        is_active: true,
                    },
                    GopModeSummary {
                        index: 1,
                        width: 1280,
                        height: 720,
                        stride: 1280,
                        pixel_format: GopPixelFormat::Bgr,
                        is_active: false,
                    },
                ],
                edid: Some(EdidSummary {
                    manufacturer_id: *b"DEL",
                    product_code: 0xA0B1,
                    preferred_resolution: Some((1920, 1080)),
                    raw_len: 128,
                }),
            },
        ],
        input: InputDeviceInventory::default(),
        usb_interfaces: vec![UsbInterfaceInfo {
            handle_index: 0,
            vendor_id: 0x28DE,
            product_id: 0x1205,
            bcd_device: 0x0100,
            device_class: 0,
            interface_number: 2,
            interface_class: 0x03,
            interface_subclass: 0x00,
            interface_protocol: 0x00,
            num_endpoints: 1,
            manufacturer: Some(String::from("Valve Software")),
            product: Some(String::from("Steam Deck Controller")),
            device_path: None,
            endpoints: vec![UsbEndpointInfo {
                address: 0x81,
                attributes: 0x03,
                max_packet_size: 64,
                interval: 4,
            }],
        }],
    };

    // Display #00 summary shows its own active mode, EDID, all 30 modes without truncation, and USB endpoints.
    let screen0 = format_screen_summary_lines_for_display(&report, 0);
    let joined0 = screen0.join("\n");
    assert!(
        joined0.contains("GOP #00 (1/2)"),
        "missing display #00 header:\n{joined0}"
    );
    assert!(
        joined0.contains("EDID=SDC:4168"),
        "missing display #00 EDID:\n{joined0}"
    );
    assert!(
        !joined0.contains("more)"),
        "GOP mode list must not arbitrarily truncate:\n{joined0}"
    );
    for i in 0usize..30 {
        let token = format!("{}:{}x{}", i, 640 + i * 64, 480 + i * 32);
        assert!(
            joined0.contains(&token),
            "missing GOP mode {token} in display #00 screen summary:\n{joined0}"
        );
    }
    for line in &screen0 {
        if line.starts_with("GOP Modes:") || line.starts_with("          ") {
            assert!(
                line.len() <= 78,
                "wrapped mode line too wide ({}): {line}",
                line.len()
            );
        }
    }
    assert!(
        screen0
            .iter()
            .any(|l| l.contains("28DE:1205") && l.contains("[ep81:INT(64B)]")),
        "on-screen USB summary must include endpoint info:\n{joined0}"
    );

    // Display #01 summary shows its own #01 active mode, EDID, and modes rather than #00's.
    let screen1 = format_screen_summary_lines_for_display(&report, 1);
    let joined1 = screen1.join("\n");
    assert!(
        joined1.contains("GOP #01 (2/2)"),
        "missing display #01 header:\n{joined1}"
    );
    assert!(
        joined1.contains("ACTIVE 1920x1080"),
        "missing display #01 active mode:\n{joined1}"
    );
    assert!(
        joined1.contains("EDID=DEL:A0B1"),
        "missing display #01 EDID:\n{joined1}"
    );
    assert!(
        joined1.contains("1:1280x720"),
        "missing display #01 secondary mode:\n{joined1}"
    );
}
