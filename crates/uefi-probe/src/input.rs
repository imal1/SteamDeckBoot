use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub const SCAN_CODE_UP: u16 = 0x0001;
pub const SCAN_CODE_DOWN: u16 = 0x0002;
pub const SCAN_CODE_RIGHT: u16 = 0x0003;
pub const SCAN_CODE_LEFT: u16 = 0x0004;
pub const SCAN_CODE_HOME: u16 = 0x0005;
pub const SCAN_CODE_END: u16 = 0x0006;
pub const SCAN_CODE_INSERT: u16 = 0x0007;
pub const SCAN_CODE_DELETE: u16 = 0x0008;
pub const SCAN_CODE_PAGE_UP: u16 = 0x0009;
pub const SCAN_CODE_PAGE_DOWN: u16 = 0x000A;
pub const SCAN_CODE_ESCAPE: u16 = 0x0017;
pub const SCAN_CODE_VOLUME_UP: u16 = 0x0080;
pub const SCAN_CODE_VOLUME_DOWN: u16 = 0x0081;

/// Firmware-independent key representation mirroring UEFI `InputKey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCode {
    Printable(u16),
    Special(u16),
}

/// Live input event captured from any of the four UEFI firmware-native input protocols.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeInputEvent {
    SimpleTextInput {
        handle_index: usize,
        is_con_in: bool,
        key: KeyCode,
    },
    SimpleTextInputEx {
        handle_index: usize,
        is_con_in: bool,
        key: KeyCode,
        shift_state: Option<u32>,
        toggle_state: Option<u8>,
    },
    SimplePointer {
        handle_index: usize,
        dx: i32,
        dy: i32,
        dz: i32,
        left: bool,
        right: bool,
    },
    AbsolutePointer {
        handle_index: usize,
        x: u64,
        y: u64,
        z: u64,
        min_x: u64,
        max_x: u64,
        min_y: u64,
        max_y: u64,
        active_buttons: u32,
    },
}

/// Returns `true` when an input event requests a clean return to UEFI firmware (`ESC`, `q`, `Q`).
#[must_use]
pub const fn is_exit_event(event: &ProbeInputEvent) -> bool {
    let key = match *event {
        ProbeInputEvent::SimpleTextInput { key, .. }
        | ProbeInputEvent::SimpleTextInputEx { key, .. } => key,
        ProbeInputEvent::SimplePointer { .. } | ProbeInputEvent::AbsolutePointer { .. } => {
            return false;
        }
    };

    matches!(
        key,
        KeyCode::Special(SCAN_CODE_ESCAPE) | KeyCode::Printable(0x0071 | 0x0051)
    )
}

/// Normalizes an absolute axis reading within `[min, max]` to `0..=100` percent.
#[must_use]
pub fn normalize_axis_percent(value: u64, min: u64, max: u64) -> Option<u8> {
    if max <= min {
        return None;
    }
    let span = u128::from(max - min);
    let clamped = value.clamp(min, max);
    let offset = u128::from(clamped - min);
    let pct = (offset * 100) / span;
    Some(pct.min(100) as u8)
}

/// Formats an input event into a concise diagnostic line for serial and on-screen echo.
#[must_use]
pub fn format_input_event(event: &ProbeInputEvent) -> String {
    match *event {
        ProbeInputEvent::SimpleTextInput {
            handle_index,
            is_con_in,
            key,
        } => {
            let src = if is_con_in { "ConIn" } else { "dev" };
            format!("[Input #{handle_index:02}/{src}] {}", format_key_code(key))
        }
        ProbeInputEvent::SimpleTextInputEx {
            handle_index,
            is_con_in,
            key,
            shift_state,
            toggle_state,
        } => {
            let src = if is_con_in { "ConIn" } else { "dev" };
            let mut line = format!(
                "[InputEx #{handle_index:02}/{src}] {}",
                format_key_code(key)
            );
            if let Some(shift) = shift_state {
                line.push_str(&format!(" shift=0x{shift:08X}"));
            }
            if let Some(toggle) = toggle_state {
                line.push_str(&format!(" toggle=0x{toggle:02X}"));
            }
            line
        }
        ProbeInputEvent::SimplePointer {
            handle_index,
            dx,
            dy,
            dz,
            left,
            right,
        } => {
            format!(
                "[Pointer #{handle_index:02}] dx={dx} dy={dy} dz={dz} L={} R={}",
                u8::from(left),
                u8::from(right)
            )
        }
        ProbeInputEvent::AbsolutePointer {
            handle_index,
            x,
            y,
            z,
            min_x,
            max_x,
            min_y,
            max_y,
            active_buttons,
        } => {
            let px = normalize_axis_percent(x, min_x, max_x)
                .map_or_else(|| String::from("?%"), |p| format!("{p}%"));
            let py = normalize_axis_percent(y, min_y, max_y)
                .map_or_else(|| String::from("?%"), |p| format!("{p}%"));
            format!(
                "[AbsPointer #{handle_index:02}] x={x}({px}) y={y}({py}) z={z} btn=0x{active_buttons:X}"
            )
        }
    }
}

fn format_key_code(key: KeyCode) -> String {
    match key {
        KeyCode::Special(code) => {
            let name = match code {
                SCAN_CODE_UP => "UP",
                SCAN_CODE_DOWN => "DOWN",
                SCAN_CODE_RIGHT => "RIGHT",
                SCAN_CODE_LEFT => "LEFT",
                SCAN_CODE_HOME => "HOME",
                SCAN_CODE_END => "END",
                SCAN_CODE_INSERT => "INS",
                SCAN_CODE_DELETE => "DEL",
                SCAN_CODE_PAGE_UP => "PGUP",
                SCAN_CODE_PAGE_DOWN => "PGDN",
                0x000B => "F1",
                0x000C => "F2",
                0x000D => "F3",
                0x000E => "F4",
                0x000F => "F5",
                0x0010 => "F6",
                0x0011 => "F7",
                0x0012 => "F8",
                0x0013 => "F9",
                0x0014 => "F10",
                0x0015 => "F11",
                0x0016 => "F12",
                SCAN_CODE_ESCAPE => "ESC",
                SCAN_CODE_VOLUME_UP => "VOL_UP",
                SCAN_CODE_VOLUME_DOWN => "VOL_DOWN",
                _ => "SCAN",
            };
            format!("{name} (0x{code:04X})")
        }
        KeyCode::Printable(code) => match code {
            0x0008 => String::from("BACKSPACE (0x0008)"),
            0x0009 => String::from("TAB (0x0009)"),
            0x000A => String::from("LF (0x000A)"),
            0x000D => String::from("ENTER (0x000D)"),
            0x0020 => String::from("SPACE (0x0020)"),
            0x0021..=0x007E => {
                let ch = char::from(code as u8);
                format!("'{ch}' (0x{code:04X})")
            }
            _ => format!("CHAR (0x{code:04X})"),
        },
    }
}

/// Fixed-capacity FIFO buffer of formatted live input lines for the on-screen echo panel.
#[derive(Debug, Clone)]
pub struct EventRing {
    capacity: usize,
    entries: Vec<String>,
}

impl EventRing {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: Vec::new(),
        }
    }

    pub fn push(&mut self, line: String) {
        if self.entries.len() >= self.capacity {
            self.entries.remove(0);
        }
        self.entries.push(line);
    }

    #[must_use]
    pub fn lines(&self) -> &[String] {
        &self.entries
    }
}
