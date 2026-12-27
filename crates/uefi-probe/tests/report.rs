use uefi_probe::edid::EdidSummary;
use uefi_probe::orientation::{GopModeSummary, GopPixelFormat};
use uefi_probe::report::{
    GopDisplayReport, InputDeviceInventory, ProbeReport, format_screen_summary_lines,
    format_serial_report,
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
