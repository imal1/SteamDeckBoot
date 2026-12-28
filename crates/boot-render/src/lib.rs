#![no_std]

extern crate alloc;

pub mod ascii_fallback;
#[cfg(feature = "backend-tiny-skia")]
mod backend_tiny_skia;
#[cfg(feature = "backend-vello-cpu")]
mod backend_vello_cpu;
pub mod font;
pub mod menu_render;
#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
mod painter;
pub mod rotation;
mod scene;
mod sha256;

use alloc::vec;
use alloc::vec::Vec;

pub use ascii_fallback::{
    AsciiEmergencyEntry, AsciiEmergencyMenu, render_ascii_emergency_screen,
    render_ascii_emergency_surface, render_ascii_emergency_text,
};
pub use menu_render::{
    BannerLevel, DEFAULT_ACTION_BAR, MenuBanner, MenuEntryView, MenuTheme, MenuView, card_hit_index,
};
#[cfg(feature = "backend-tiny-skia")]
pub use menu_render::{render_graphical_menu, render_graphical_menu_for_physical};
pub use rotation::{
    GENERIC_PORTRAIT_DEFAULT_ROTATION, PanelRotation, STEAM_DECK_LCD_DEFAULT_ROTATION,
    STEAM_DECK_OLED_DEFAULT_ROTATION, detect_panel_rotation, rotate_surface,
};
pub use scene::{
    BootMenuScene, BootTargetItem, BootTargetKind, DEFAULT_HEIGHT, DEFAULT_WIDTH, DirtyRect,
};
pub use sha256::{sha256_bytes, sha256_hex};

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

    /// Converts straight 8-bit RGBA into premultiplied RGBA8888 bytes (`r, g, b <= a`),
    /// preserving exact channel values when `a == 255`.
    #[must_use]
    pub const fn to_premultiplied_rgba_bytes(self) -> [u8; 4] {
        if self.a == 255 {
            return [self.r, self.g, self.b, 255];
        }
        if self.a == 0 {
            return [0, 0, 0, 0];
        }
        let a = self.a as u16;
        let r = ((self.r as u16) * a + 127) / 255;
        let g = ((self.g as u16) * a + 127) / 255;
        let b = ((self.b as u16) * a + 127) / 255;
        [r as u8, g as u8, b as u8, self.a]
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

    #[must_use]
    pub fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }

    /// Computes the SHA-256 digest over the raw RGBA8888 pixel bytes.
    #[must_use]
    pub fn sha256(&self) -> [u8; 32] {
        sha256_bytes(&self.pixels)
    }

    /// Exports tightly packed 24-bit RGB bytes (3 bytes/pixel, row-major) for
    /// PPM/screenshot verification.
    #[must_use]
    pub fn to_rgb24(&self) -> Vec<u8> {
        let mut rgb = Vec::with_capacity((self.pixels.len() / 4) * 3);
        for px in self.pixels.as_chunks::<4>().0 {
            rgb.push(px[0]);
            rgb.push(px[1]);
            rgb.push(px[2]);
        }
        rgb
    }

    /// Fills every pixel in the surface with `color`, premultiplying RGB by alpha
    /// to uphold the ADR-0004 premultiplied RGBA8888 surface invariant.
    pub fn clear(&mut self, color: RgbaColor) {
        self.pixels
            .as_chunks_mut::<4>()
            .0
            .fill(color.to_premultiplied_rgba_bytes());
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

/// Converts one RGBA8888 pixel into UEFI GOP `PixelFormat::Bgr` byte order (`[B, G, R, 0]`).
#[must_use]
pub const fn rgba_to_bgrx_bytes(rgba: [u8; 4]) -> [u8; 4] {
    [rgba[2], rgba[1], rgba[0], 0]
}

/// Converts one RGBA8888 pixel into UEFI GOP `PixelFormat::Rgb` byte order (`[R, G, B, 0]`).
#[must_use]
pub const fn rgba_to_rgbx_bytes(rgba: [u8; 4]) -> [u8; 4] {
    [rgba[0], rgba[1], rgba[2], 0]
}

/// Candidate 2D CPU rasterization backends evaluated for the Shared Render Core.
#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderBackend {
    #[cfg(feature = "backend-tiny-skia")]
    TinySkia,
    #[cfg(feature = "backend-vello-cpu")]
    VelloCpu,
}

#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
impl RenderBackend {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            #[cfg(feature = "backend-tiny-skia")]
            Self::TinySkia => "tiny-skia",
            #[cfg(feature = "backend-vello-cpu")]
            Self::VelloCpu => "vello_cpu",
        }
    }
}

/// Errors returned by Shared Render Core scene rendering APIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderError {
    SurfaceSizeMismatch,
    SelectedIndexOutOfBounds,
    BackendAllocationFailed,
}

#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
fn validate_scene_and_surface(
    scene: &BootMenuScene,
    surface: &FrameSurface,
) -> Result<(), RenderError> {
    if scene.width != surface.width() || scene.height != surface.height() {
        return Err(RenderError::SurfaceSizeMismatch);
    }
    if !scene.targets.is_empty() && scene.selected_index >= scene.targets.len() {
        return Err(RenderError::SelectedIndexOutOfBounds);
    }
    Ok(())
}

/// Locked production 2D rasterization backend selected by ADR-0004 after
/// Milestone 0 UEFI + host benchmarking.
#[cfg(feature = "backend-tiny-skia")]
pub const LOCKED_BACKEND: RenderBackend = RenderBackend::TinySkia;

/// Renders the entire `BootMenuScene` using the ADR-0004 locked default backend.
#[cfg(feature = "backend-tiny-skia")]
pub fn render_boot_menu(
    scene: &BootMenuScene,
    surface: &mut FrameSurface,
) -> Result<(), RenderError> {
    render_scene(LOCKED_BACKEND, scene, surface)
}

/// Incrementally redraws only the Boot Target card dirty regions affected by
/// changing selection from `prev_selected` to `scene.selected_index`, using the
/// ADR-0004 locked default backend.
#[cfg(feature = "backend-tiny-skia")]
pub fn render_boot_menu_selection_change(
    scene: &BootMenuScene,
    prev_selected: usize,
    surface: &mut FrameSurface,
) -> Result<Vec<DirtyRect>, RenderError> {
    render_selection_change(LOCKED_BACKEND, scene, prev_selected, surface)
}

/// Renders the entire `BootMenuScene` into `surface` using the chosen backend.
#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
pub fn render_scene(
    backend: RenderBackend,
    scene: &BootMenuScene,
    surface: &mut FrameSurface,
) -> Result<(), RenderError> {
    validate_scene_and_surface(scene, surface)?;
    match backend {
        #[cfg(feature = "backend-tiny-skia")]
        RenderBackend::TinySkia => backend_tiny_skia::render_full(scene, surface),
        #[cfg(feature = "backend-vello-cpu")]
        RenderBackend::VelloCpu => backend_vello_cpu::render_full(scene, surface),
    }
}

/// Incrementally redraws only the Boot Target card dirty regions affected by
/// changing selection from `prev_selected` to `scene.selected_index`.
#[cfg(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu"))]
pub fn render_selection_change(
    backend: RenderBackend,
    scene: &BootMenuScene,
    prev_selected: usize,
    surface: &mut FrameSurface,
) -> Result<Vec<DirtyRect>, RenderError> {
    validate_scene_and_surface(scene, surface)?;
    if !scene.targets.is_empty() && prev_selected >= scene.targets.len() {
        return Err(RenderError::SelectedIndexOutOfBounds);
    }

    if scene.targets.is_empty() || prev_selected == scene.selected_index {
        return Ok(Vec::new());
    }

    let mut updates = Vec::with_capacity(2);
    for card_index in [prev_selected, scene.selected_index] {
        if let Some(dirty) = scene.card_dirty_rect(card_index) {
            updates.push((card_index, dirty));
        }
    }

    match backend {
        #[cfg(feature = "backend-tiny-skia")]
        RenderBackend::TinySkia => {
            backend_tiny_skia::render_cards_dirty_rects(scene, &updates, surface)?;
        }
        #[cfg(feature = "backend-vello-cpu")]
        RenderBackend::VelloCpu => {
            for &(card_index, dirty) in &updates {
                backend_vello_cpu::render_card_dirty_rect(scene, card_index, dirty, surface)?;
            }
        }
    }

    Ok(updates.into_iter().map(|(_, dirty)| dirty).collect())
}
