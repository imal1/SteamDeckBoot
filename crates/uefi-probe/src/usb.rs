use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Valve Corporation USB Vendor ID (Steam Deck built-in controller = `28DE:1205`).
pub const VALVE_VID: u16 = 0x28DE;

/// Steam Deck Neptune integrated controller USB Product ID.
pub const VALVE_NEPTUNE_PID: u16 = 0x1205;

/// USB Human Interface Device (HID) interface class code.
pub const USB_CLASS_HID: u8 = 0x03;

/// Read-only USB endpoint descriptor metadata copied out of packed UEFI structs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsbEndpointInfo {
    pub address: u8,
    pub attributes: u8,
    pub max_packet_size: u16,
    pub interval: u8,
}

impl UsbEndpointInfo {
    #[must_use]
    pub const fn transfer_type_str(self) -> &'static str {
        match self.attributes & 0x03 {
            0x00 => "CTRL",
            0x01 => "ISO",
            0x02 => "BULK",
            0x03 => "INT",
            _ => "?",
        }
    }
}

/// Read-only USB interface summary gathered via `EFI_USB_IO_PROTOCOL` (`GetProtocol`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbInterfaceInfo {
    pub handle_index: usize,
    pub vendor_id: u16,
    pub product_id: u16,
    pub bcd_device: u16,
    pub device_class: u8,
    pub interface_number: u8,
    pub interface_class: u8,
    pub interface_subclass: u8,
    pub interface_protocol: u8,
    pub num_endpoints: u8,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub device_path: Option<String>,
    pub endpoints: Vec<UsbEndpointInfo>,
}

/// High-level functional classification for enumerated USB interfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbInterfaceTag {
    ValveController,
    HidKeyboard,
    HidMouse,
    HidGeneric,
    MassStorage,
    Hub,
    Other,
}

impl UsbInterfaceTag {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ValveController => "VALVE-CTRL",
            Self::HidKeyboard => "HID-KBD",
            Self::HidMouse => "HID-MOUSE",
            Self::HidGeneric => "HID",
            Self::MassStorage => "STORAGE",
            Self::Hub => "HUB",
            Self::Other => "USB",
        }
    }
}

/// Returns `true` when the USB Vendor ID belongs to Valve Corporation (`0x28DE`).
#[must_use]
pub const fn is_valve_device(vendor_id: u16) -> bool {
    vendor_id == VALVE_VID
}

/// Returns `true` when the USB interface class is HID (`0x03`).
#[must_use]
pub const fn is_hid_interface(interface_class: u8) -> bool {
    interface_class == USB_CLASS_HID
}

/// Classifies a USB interface for probe highlighting (Valve controller & HID devices first).
#[must_use]
pub const fn classify_usb_interface(info: &UsbInterfaceInfo) -> UsbInterfaceTag {
    if is_valve_device(info.vendor_id) {
        return UsbInterfaceTag::ValveController;
    }
    match (
        info.interface_class,
        info.interface_subclass,
        info.interface_protocol,
    ) {
        (USB_CLASS_HID, 0x01, 0x01) => UsbInterfaceTag::HidKeyboard,
        (USB_CLASS_HID, 0x01, 0x02) => UsbInterfaceTag::HidMouse,
        (USB_CLASS_HID, _, _) => UsbInterfaceTag::HidGeneric,
        (0x08, _, _) => UsbInterfaceTag::MassStorage,
        (0x09, _, _) => UsbInterfaceTag::Hub,
        _ => UsbInterfaceTag::Other,
    }
}

/// Formats compact bracketed endpoint summaries (e.g. `[ep81:INT(64B)]`), or an
/// empty string when no endpoints were reported.
#[must_use]
pub fn format_usb_endpoints(endpoints: &[UsbEndpointInfo]) -> String {
    if endpoints.is_empty() {
        return String::new();
    }
    let mut out = String::from("[");
    for (idx, ep) in endpoints.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        out.push_str(&format!(
            "ep{:02X}:{}({}B)",
            ep.address,
            ep.transfer_type_str(),
            ep.max_packet_size
        ));
    }
    out.push(']');
    out
}

/// Formats a concise single-line summary for serial logs and on-screen display.
#[must_use]
pub fn format_usb_interface_line(info: &UsbInterfaceInfo) -> String {
    let tag = classify_usb_interface(info).label();
    let mut line = format!(
        "#{:02} [{tag}] {:04X}:{:04X} if={} cls={:02X}/{:02X}/{:02X}",
        info.handle_index,
        info.vendor_id,
        info.product_id,
        info.interface_number,
        info.interface_class,
        info.interface_subclass,
        info.interface_protocol,
    );

    if let Some(product) = &info.product {
        line.push(' ');
        line.push('"');
        line.push_str(product);
        line.push('"');
    } else if let Some(mfg) = &info.manufacturer {
        line.push(' ');
        line.push('"');
        line.push_str(mfg);
        line.push('"');
    }

    let endpoints = format_usb_endpoints(&info.endpoints);
    if !endpoints.is_empty() {
        line.push(' ');
        line.push_str(&endpoints);
    }

    line
}
