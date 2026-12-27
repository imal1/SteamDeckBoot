use uefi_probe::usb::{
    USB_CLASS_HID, UsbEndpointInfo, UsbInterfaceInfo, UsbInterfaceTag, VALVE_VID,
    classify_usb_interface, format_usb_endpoints, format_usb_interface_line, is_hid_interface,
    is_valve_device,
};

fn sample_usb(
    vendor_id: u16,
    product_id: u16,
    interface_number: u8,
    interface_class: u8,
    interface_subclass: u8,
    interface_protocol: u8,
    product: Option<&str>,
) -> UsbInterfaceInfo {
    UsbInterfaceInfo {
        handle_index: 0,
        vendor_id,
        product_id,
        bcd_device: 0x0100,
        device_class: 0,
        interface_number,
        interface_class,
        interface_subclass,
        interface_protocol,
        num_endpoints: 1,
        manufacturer: None,
        product: product.map(String::from),
        device_path: None,
        endpoints: vec![UsbEndpointInfo {
            address: 0x81,
            attributes: 0x03, // Interrupt
            max_packet_size: 64,
            interval: 4,
        }],
    }
}

#[test]
fn identifies_valve_neptune_controller_and_formats_highlight_tag() {
    assert!(is_valve_device(VALVE_VID));
    assert!(!is_valve_device(0x0627));
    assert!(is_hid_interface(USB_CLASS_HID));
    assert!(!is_hid_interface(0x08));

    let neptune = sample_usb(
        0x28DE,
        0x1205,
        2,
        0x03,
        0x00,
        0x00,
        Some("Steam Deck Controller"),
    );
    assert_eq!(
        classify_usb_interface(&neptune),
        UsbInterfaceTag::ValveController
    );

    let line = format_usb_interface_line(&neptune);
    assert!(line.contains("28DE:1205"), "line missing VID:PID: {line}");
    assert!(
        line.contains("VALVE"),
        "line missing Valve highlight: {line}"
    );
    assert!(line.contains("if=2"), "line missing interface num: {line}");
    assert!(
        line.contains("03/00/00"),
        "line missing class tuple: {line}"
    );
    assert!(
        line.contains("Steam Deck Controller"),
        "line missing product name: {line}"
    );
    assert!(
        line.contains("ep81:INT(64B)"),
        "line missing endpoint summary: {line}"
    );
}

#[test]
fn classifies_standard_hid_storage_and_hub_interfaces() {
    let kbd = sample_usb(
        0x0627,
        0x0001,
        0,
        0x03,
        0x01,
        0x01,
        Some("QEMU USB Keyboard"),
    );
    assert_eq!(classify_usb_interface(&kbd), UsbInterfaceTag::HidKeyboard);
    assert!(format_usb_interface_line(&kbd).contains("HID-KBD"));

    let mouse = sample_usb(0x0627, 0x0001, 0, 0x03, 0x01, 0x02, Some("QEMU USB Mouse"));
    assert_eq!(classify_usb_interface(&mouse), UsbInterfaceTag::HidMouse);
    assert!(format_usb_interface_line(&mouse).contains("HID-MOUSE"));

    let tablet = sample_usb(0x0627, 0x0001, 0, 0x03, 0x00, 0x00, Some("QEMU USB Tablet"));
    assert_eq!(classify_usb_interface(&tablet), UsbInterfaceTag::HidGeneric);
    assert!(format_usb_interface_line(&tablet).contains("HID"));

    let disk = sample_usb(0x0781, 0x5583, 0, 0x08, 0x06, 0x50, None);
    assert_eq!(classify_usb_interface(&disk), UsbInterfaceTag::MassStorage);

    let hub = sample_usb(0x1D6B, 0x0003, 0, 0x09, 0x00, 0x00, None);
    assert_eq!(classify_usb_interface(&hub), UsbInterfaceTag::Hub);
}

#[test]
fn formats_compact_usb_endpoint_list_for_serial_and_screen() {
    assert_eq!(format_usb_endpoints(&[]), "");

    let single = [UsbEndpointInfo {
        address: 0x81,
        attributes: 0x03,
        max_packet_size: 64,
        interval: 4,
    }];
    assert_eq!(format_usb_endpoints(&single), "[ep81:INT(64B)]");

    let multi = [
        UsbEndpointInfo {
            address: 0x81,
            attributes: 0x03,
            max_packet_size: 64,
            interval: 4,
        },
        UsbEndpointInfo {
            address: 0x02,
            attributes: 0x02,
            max_packet_size: 512,
            interval: 0,
        },
    ];
    assert_eq!(
        format_usb_endpoints(&multi),
        "[ep81:INT(64B) ep02:BULK(512B)]"
    );
}
