#![no_std]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

/// Four-channel 8-bit RGBA color used by the Shared Render Core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RgbaColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl RgbaColor {
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    #[must_use]
    pub const fn to_rgba_bytes(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

/// Platform-independent RGBA8888 pixel surface produced by the Shared Render Core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameSurface {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl FrameSurface {
    /// Allocates a zero-initialized RGBA8888 surface, returning `None` if either
    /// dimension is zero or the byte size overflows `usize`.
    #[must_use]
    pub fn try_new(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let byte_len = usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?
            .checked_mul(4)?;
        Some(Self {
            width,
            height,
            pixels: vec![0; byte_len],
        })
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Fills every pixel in the surface with `color`.
    pub fn clear(&mut self, color: RgbaColor) {
        self.pixels
            .as_chunks_mut::<4>()
            .0
            .fill(color.to_rgba_bytes());
    }

    /// Returns the pixel color at `(x, y)` or `None` when out of bounds.
    #[must_use]
    pub fn pixel_at(&self, x: u32, y: u32) -> Option<RgbaColor> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let offset = (usize::try_from(y).ok()? * usize::try_from(self.width).ok()?
            + usize::try_from(x).ok()?)
            * 4;
        Some(RgbaColor::new(
            self.pixels[offset],
            self.pixels[offset + 1],
            self.pixels[offset + 2],
            self.pixels[offset + 3],
        ))
    }
}
