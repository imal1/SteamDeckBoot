/// Logical-to-raw framebuffer clockwise rotation applied when presenting to a physical panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotation {
    Deg0,
    Deg90Cw,
    Deg180,
    Deg270Cw,
}

impl Rotation {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deg0 => "0 deg",
            Self::Deg90Cw => "90 deg CW",
            Self::Deg180 => "180 deg",
            Self::Deg270Cw => "270 deg CW",
        }
    }

    /// Logical `(width, height)` before applying this rotation to a raw `(raw_w, raw_h)` buffer.
    #[must_use]
    pub const fn logical_dimensions(self, raw_w: usize, raw_h: usize) -> (usize, usize) {
        match self {
            Self::Deg0 | Self::Deg180 => (raw_w, raw_h),
            Self::Deg90Cw | Self::Deg270Cw => (raw_h, raw_w),
        }
    }

    /// Maps logical `(lx, ly)` coordinates to raw framebuffer `(rx, ry)` coordinates.
    ///
    /// Returns `None` if `(lx, ly)` is outside the logical bounds or if either raw dimension is 0.
    #[must_use]
    pub const fn map_logical_to_raw(
        self,
        lx: usize,
        ly: usize,
        raw_w: usize,
        raw_h: usize,
    ) -> Option<(usize, usize)> {
        if raw_w == 0 || raw_h == 0 {
            return None;
        }
        let (lw, lh) = self.logical_dimensions(raw_w, raw_h);
        if lx >= lw || ly >= lh {
            return None;
        }
        let coords = match self {
            Self::Deg0 => (lx, ly),
            Self::Deg90Cw => (raw_w - 1 - ly, lx),
            Self::Deg180 => (raw_w - 1 - lx, raw_h - 1 - ly),
            Self::Deg270Cw => (ly, raw_h - 1 - lx),
        };
        Some(coords)
    }
}

/// 24-bit sRGB pixel color independent of firmware framebuffer channel order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// Top-Left `(0, 0)` orientation corner marker color (Red).
pub const CORNER_TL_RED: Rgb = Rgb::new(0xE5, 0x39, 0x35);
/// Top-Right `(W-1, 0)` orientation corner marker color (Green).
pub const CORNER_TR_GREEN: Rgb = Rgb::new(0x43, 0xA0, 0x47);
/// Bottom-Left `(0, H-1)` orientation corner marker color (Blue).
pub const CORNER_BL_BLUE: Rgb = Rgb::new(0x1E, 0x88, 0xE5);
/// Bottom-Right `(W-1, H-1)` orientation corner marker color (Yellow).
pub const CORNER_BR_YELLOW: Rgb = Rgb::new(0xFD, 0xD8, 0x35);

/// UEFI GOP pixel format representation independent of `uefi` crate bindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GopPixelFormat {
    Rgb,
    Bgr,
    Bitmask {
        red: u32,
        green: u32,
        blue: u32,
        reserved: u32,
    },
    BltOnly,
}

impl GopPixelFormat {
    #[must_use]
    pub const fn short_name(self) -> &'static str {
        match self {
            Self::Rgb => "RGBR8",
            Self::Bgr => "BGRR8",
            Self::Bitmask { .. } => "Bitmask",
            Self::BltOnly => "BltOnly",
        }
    }
}

/// Summary of a single GOP mode reported by UEFI firmware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GopModeSummary {
    pub index: u32,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub pixel_format: GopPixelFormat,
    pub is_active: bool,
}

/// Encodes an [`Rgb`] color into a little-endian 32-bit framebuffer pixel word.
///
/// Returns `None` for [`GopPixelFormat::BltOnly`], which forbids direct framebuffer writes.
#[must_use]
pub const fn encode_pixel(rgb: Rgb, format: GopPixelFormat) -> Option<u32> {
    match format {
        GopPixelFormat::Rgb => Some(u32::from_le_bytes([rgb.r, rgb.g, rgb.b, 0])),
        GopPixelFormat::Bgr => Some(u32::from_le_bytes([rgb.b, rgb.g, rgb.r, 0])),
        GopPixelFormat::Bitmask {
            red,
            green,
            blue,
            reserved: _,
        } => {
            Some(pack_channel(rgb.r, red) | pack_channel(rgb.g, green) | pack_channel(rgb.b, blue))
        }
        GopPixelFormat::BltOnly => None,
    }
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

/// Verifies that the four sampled corner pixels match the expected TL/TR/BL/BR marker colors.
#[must_use]
pub fn verify_corner_markers(tl: Rgb, tr: Rgb, bl: Rgb, br: Rgb) -> bool {
    tl == CORNER_TL_RED && tr == CORNER_TR_GREEN && bl == CORNER_BL_BLUE && br == CORNER_BR_YELLOW
}
