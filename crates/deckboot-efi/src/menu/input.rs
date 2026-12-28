//! UEFI input normalization for keyboard (`SimpleTextInput`/`SimpleTextInputEx`),
//! relative pointer (`SimplePointer`), rotated touchscreen (`AbsolutePointer`), and an
//! optional minimal USB HID interrupt polling hook (`UsbHidNavFallback`) ready for
//! Steam Deck real-hardware fallback if Ticket #2 requires it.

use boot_render::PanelRotation;

pub const SCAN_CODE_UP: u16 = 0x0001;
pub const SCAN_CODE_DOWN: u16 = 0x0002;
pub const SCAN_CODE_RIGHT: u16 = 0x0003;
pub const SCAN_CODE_LEFT: u16 = 0x0004;
pub const SCAN_CODE_PAGE_UP: u16 = 0x0009;
pub const SCAN_CODE_PAGE_DOWN: u16 = 0x000A;
pub const SCAN_CODE_F2: u16 = 0x000C;
pub const SCAN_CODE_F5: u16 = 0x000F;
pub const SCAN_CODE_ESCAPE: u16 = 0x0017;
pub const SCAN_CODE_VOLUME_UP: u16 = 0x0080;
pub const SCAN_CODE_VOLUME_DOWN: u16 = 0x0081;

/// Valve USB Vendor ID for the built-in Steam Deck Neptune controller (`28DE:1205`).
pub const VALVE_USB_VENDOR_ID: u16 = 0x28DE;
/// Steam Deck built-in Neptune controller USB Product ID.
pub const STEAM_DECK_CONTROLLER_PID: u16 = 0x1205;

/// Firmware-independent keystroke value mirrored from UEFI `Input` / `InputEx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawUefiKey {
    Printable(u16),
    Special(u16),
}

/// High-level semantic input event consumed by [`crate::menu::MenuController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuInputEvent {
    MoveUp,
    MoveDown,
    Confirm,
    DeepScan,
    ToggleBootNext,
    EnterBios,
    CancelCountdown,
    SelectIndex(usize),
    ActivateIndex(usize),
}

impl MenuInputEvent {
    /// Short lowercase identifier for structured smoke/diagnostic logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MoveUp => "move_up",
            Self::MoveDown => "move_down",
            Self::Confirm => "confirm",
            Self::DeepScan => "deep_scan",
            Self::ToggleBootNext => "toggle_bootnext",
            Self::EnterBios => "enter_bios",
            Self::CancelCountdown => "cancel_countdown",
            Self::SelectIndex(_) => "select_index",
            Self::ActivateIndex(_) => "activate_index",
        }
    }
}

/// Normalizes a UEFI keystroke (`SimpleTextInput` / `SimpleTextInputEx`) into a
/// [`MenuInputEvent`].
#[must_use]
pub const fn normalize_key(key: RawUefiKey) -> Option<MenuInputEvent> {
    match key {
        RawUefiKey::Special(code) => match code {
            SCAN_CODE_UP | SCAN_CODE_LEFT | SCAN_CODE_PAGE_UP | SCAN_CODE_VOLUME_UP => {
                Some(MenuInputEvent::MoveUp)
            }
            SCAN_CODE_DOWN | SCAN_CODE_RIGHT | SCAN_CODE_PAGE_DOWN | SCAN_CODE_VOLUME_DOWN => {
                Some(MenuInputEvent::MoveDown)
            }
            SCAN_CODE_F2 => Some(MenuInputEvent::EnterBios),
            SCAN_CODE_F5 => Some(MenuInputEvent::DeepScan),
            SCAN_CODE_ESCAPE => Some(MenuInputEvent::CancelCountdown),
            0 => None,
            _ => Some(MenuInputEvent::CancelCountdown),
        },
        RawUefiKey::Printable(code) => match code {
            0 => None,
            0x000D | 0x000A | 0x0020 => Some(MenuInputEvent::Confirm),
            0x0072 | 0x0052 => Some(MenuInputEvent::DeepScan), // 'r' / 'R'
            0x0062 | 0x0042 => Some(MenuInputEvent::ToggleBootNext), // 'b' / 'B'
            0x0066 | 0x0046 => Some(MenuInputEvent::EnterBios), // 'f' / 'F' (serial-friendly BIOS hotkey)
            0x006B | 0x004B | 0x0077 | 0x0057 => Some(MenuInputEvent::MoveUp), // 'k'/'K'/'w'/'W'
            0x006A | 0x004A | 0x0073 | 0x0053 => Some(MenuInputEvent::MoveDown), // 'j'/'J'/'s'/'S'
            _ => Some(MenuInputEvent::CancelCountdown),
        },
    }
}

/// Debounced filter converting relative `SimplePointer` vertical deltas and left-button
/// transitions into discrete [`MenuInputEvent`] actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointerNavFilter {
    threshold: i32,
    accum_y: i32,
    prev_left: bool,
}

impl PointerNavFilter {
    #[must_use]
    pub const fn new(threshold: i32) -> Self {
        Self {
            threshold: if threshold > 0 { threshold } else { 64 },
            accum_y: 0,
            prev_left: false,
        }
    }

    /// Feeds one `SimplePointer` delta sample and emits at most one discrete navigation event.
    pub fn feed(&mut self, dy: i32, left_pressed: bool) -> Option<MenuInputEvent> {
        let rising_click = left_pressed && !self.prev_left;
        self.prev_left = left_pressed;
        if rising_click {
            self.accum_y = 0;
            return Some(MenuInputEvent::Confirm);
        }

        self.accum_y = self.accum_y.saturating_add(dy);
        if self.accum_y >= self.threshold {
            self.accum_y = 0;
            return Some(MenuInputEvent::MoveDown);
        }
        if self.accum_y <= -self.threshold {
            self.accum_y = 0;
            return Some(MenuInputEvent::MoveUp);
        }
        None
    }
}

impl Default for PointerNavFilter {
    fn default() -> Self {
        Self::new(96)
    }
}

/// Maps raw `AbsolutePointer` touchscreen coordinates `[min..=max]` to physical GOP pixels
/// and applies the inverse [`PanelRotation`] to recover logical `(lx, ly)` menu coordinates.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn normalize_touch_to_logical(
    x: u64,
    y: u64,
    min_x: u64,
    max_x: u64,
    min_y: u64,
    max_y: u64,
    physical_w: u32,
    physical_h: u32,
    rotation: PanelRotation,
) -> Option<(u32, u32)> {
    if physical_w == 0 || physical_h == 0 || max_x <= min_x || max_y <= min_y {
        return None;
    }
    let clamped_x = x.clamp(min_x, max_x);
    let clamped_y = y.clamp(min_y, max_y);
    let span_x = u128::from(max_x - min_x);
    let span_y = u128::from(max_y - min_y);
    let px = ((u128::from(clamped_x - min_x) * u128::from(physical_w - 1) + (span_x / 2)) / span_x)
        as u32;
    let py = ((u128::from(clamped_y - min_y) * u128::from(physical_h - 1) + (span_y / 2)) / span_y)
        as u32;
    rotation.map_physical_to_logical(px, py, physical_w, physical_h)
}

/// Minimal USB HID controller button bitmask constants used by [`HidDpadDecoder`].
///
/// NOTE: Ready to activate with live `EFI_USB_IO_PROTOCOL` interrupt polling if Ticket #2
/// real-hardware probe reveals firmware does not natively map Steam Deck D-pad/buttons
/// into `SimpleTextInput`.
pub const HID_BTN_DPAD_UP: u32 = 1 << 0;
pub const HID_BTN_DPAD_DOWN: u32 = 1 << 1;
pub const HID_BTN_A: u32 = 1 << 2;
pub const HID_BTN_X: u32 = 1 << 3;
pub const HID_BTN_Y: u32 = 1 << 4;
pub const HID_BTN_START: u32 = 1 << 5;

/// Optional fallback polling hook for direct USB HID gamepad/controller navigation.
pub trait UsbHidNavFallback {
    /// Non-blocking single poll returning at most one debounced navigation event.
    fn poll_nav_event(&mut self) -> Option<MenuInputEvent>;
}

/// Default no-op USB HID fallback used when firmware-native `SimpleTextInput` covers navigation.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopUsbHidNavFallback;

impl UsbHidNavFallback for NoopUsbHidNavFallback {
    fn poll_nav_event(&mut self) -> Option<MenuInputEvent> {
        None
    }
}

/// Rising-edge button decoder translating raw USB HID controller button bitmasks into
/// single-shot [`MenuInputEvent`] transitions (prevents repeat flooding while held).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HidDpadDecoder {
    prev_buttons: u32,
}

impl HidDpadDecoder {
    /// Decodes a button bitmask (`HID_BTN_*`) and returns an event on rising edge only.
    pub fn decode_buttons(&mut self, buttons: u32) -> Option<MenuInputEvent> {
        let pressed = buttons & !self.prev_buttons;
        self.prev_buttons = buttons;

        if (pressed & HID_BTN_DPAD_UP) != 0 {
            Some(MenuInputEvent::MoveUp)
        } else if (pressed & HID_BTN_DPAD_DOWN) != 0 {
            Some(MenuInputEvent::MoveDown)
        } else if (pressed & HID_BTN_A) != 0 {
            Some(MenuInputEvent::Confirm)
        } else if (pressed & HID_BTN_X) != 0 {
            Some(MenuInputEvent::DeepScan)
        } else if (pressed & HID_BTN_Y) != 0 {
            Some(MenuInputEvent::ToggleBootNext)
        } else if (pressed & HID_BTN_START) != 0 {
            Some(MenuInputEvent::EnterBios)
        } else {
            None
        }
    }
}
