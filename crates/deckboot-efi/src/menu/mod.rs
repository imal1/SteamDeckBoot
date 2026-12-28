//! Interactive Boot Manager menu state machine, UEFI input normalization, and
//! SMBIOS hardware-profile parsing (pure `no_std + alloc`, host-testable).

pub mod controller;
pub mod input;
pub mod smbios;

pub use controller::{MenuAction, MenuController, RenderMode};
pub use input::{
    HID_BTN_A, HID_BTN_DPAD_DOWN, HID_BTN_DPAD_UP, HID_BTN_START, HID_BTN_X, HID_BTN_Y,
    HidDpadDecoder, MenuInputEvent, NoopUsbHidNavFallback, PointerNavFilter, RawUefiKey,
    SCAN_CODE_DOWN, SCAN_CODE_ESCAPE, SCAN_CODE_F2, SCAN_CODE_F5, SCAN_CODE_LEFT,
    SCAN_CODE_PAGE_DOWN, SCAN_CODE_PAGE_UP, SCAN_CODE_RIGHT, SCAN_CODE_UP, SCAN_CODE_VOLUME_DOWN,
    SCAN_CODE_VOLUME_UP, STEAM_DECK_CONTROLLER_PID, UsbHidNavFallback, VALVE_USB_VENDOR_ID,
    normalize_key, normalize_touch_to_logical,
};
pub use smbios::{
    SmbiosTableSpan, extract_smbios_product_name, parse_smbios3_entry_point,
    parse_smbios21_entry_point,
};
