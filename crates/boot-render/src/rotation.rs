//! Four-way panel rotation, framebuffer coordinate transforms, and Steam Deck / external
//! display hardware-profile orientation detection.

use boot_config::RotationSetting;

use crate::FrameSurface;

/// Default logical-to-physical rotation for Steam Deck LCD (`Jupiter`) native 800x1280 portrait panel.
///
/// NOTE: Default angle aligned with Linux DRM `DRM_MODE_PANEL_ORIENTATION_RIGHT_UP` (90 deg CW);
/// marked for final Ticket #2 (`uefi-probe.efi`) real-hardware confirmation and overridable via
/// `rotation = "0" | "90" | "180" | "270"` in `deckboot.toml`.
pub const STEAM_DECK_LCD_DEFAULT_ROTATION: PanelRotation = PanelRotation::Deg90Cw;

/// Default logical-to-physical rotation for Steam Deck OLED (`Galileo`) native 800x1280 portrait panel.
///
/// NOTE: Default angle aligned with Linux DRM `DRM_MODE_PANEL_ORIENTATION_RIGHT_UP` (90 deg CW);
/// marked for final Ticket #2 (`uefi-probe.efi`) real-hardware confirmation and overridable via
/// `rotation = "0" | "90" | "180" | "270"` in `deckboot.toml`.
pub const STEAM_DECK_OLED_DEFAULT_ROTATION: PanelRotation = PanelRotation::Deg90Cw;

/// Default fallback rotation for unrecognized portrait panels (`physical_w < physical_h`).
pub const GENERIC_PORTRAIT_DEFAULT_ROTATION: PanelRotation = PanelRotation::Deg90Cw;

/// Logical-to-physical clockwise rotation applied when presenting to a UEFI GOP panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelRotation {
    Deg0,
    Deg90Cw,
    Deg180,
    Deg270Cw,
}

impl PanelRotation {
    /// Human-readable label for logs and UI status hints.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deg0 => "0 deg",
            Self::Deg90Cw => "90 deg CW",
            Self::Deg180 => "180 deg",
            Self::Deg270Cw => "270 deg CW",
        }
    }

    /// Converts an explicit TOML `RotationSetting` override into a concrete `PanelRotation`,
    /// returning `None` for `RotationSetting::Auto`.
    #[must_use]
    pub const fn from_override(setting: RotationSetting) -> Option<Self> {
        match setting {
            RotationSetting::Auto => None,
            RotationSetting::Deg0 => Some(Self::Deg0),
            RotationSetting::Deg90 => Some(Self::Deg90Cw),
            RotationSetting::Deg180 => Some(Self::Deg180),
            RotationSetting::Deg270 => Some(Self::Deg270Cw),
        }
    }

    /// Logical `(width, height)` canvas rendered before applying this rotation to a physical
    /// `(physical_w, physical_h)` GOP framebuffer.
    #[must_use]
    pub const fn logical_dimensions(self, physical_w: u32, physical_h: u32) -> (u32, u32) {
        match self {
            Self::Deg0 | Self::Deg180 => (physical_w, physical_h),
            Self::Deg90Cw | Self::Deg270Cw => (physical_h, physical_w),
        }
    }

    /// Physical `(width, height)` produced when rotating a logical `(logical_w, logical_h)` surface.
    #[must_use]
    pub const fn physical_dimensions(self, logical_w: u32, logical_h: u32) -> (u32, u32) {
        match self {
            Self::Deg0 | Self::Deg180 => (logical_w, logical_h),
            Self::Deg90Cw | Self::Deg270Cw => (logical_h, logical_w),
        }
    }

    /// Maps logical `(lx, ly)` coordinates to physical framebuffer `(px, py)` coordinates.
    #[must_use]
    pub const fn map_logical_to_physical(
        self,
        lx: u32,
        ly: u32,
        physical_w: u32,
        physical_h: u32,
    ) -> Option<(u32, u32)> {
        if physical_w == 0 || physical_h == 0 {
            return None;
        }
        let (lw, lh) = self.logical_dimensions(physical_w, physical_h);
        if lx >= lw || ly >= lh {
            return None;
        }
        let mapped = match self {
            Self::Deg0 => (lx, ly),
            Self::Deg90Cw => (physical_w - 1 - ly, lx),
            Self::Deg180 => (physical_w - 1 - lx, physical_h - 1 - ly),
            Self::Deg270Cw => (ly, physical_h - 1 - lx),
        };
        Some(mapped)
    }

    /// Inverse of [`Self::map_logical_to_physical`]: maps physical `(px, py)` (e.g. touchscreen
    /// pointer coordinates) back into logical `(lx, ly)` menu coordinates.
    #[must_use]
    pub const fn map_physical_to_logical(
        self,
        px: u32,
        py: u32,
        physical_w: u32,
        physical_h: u32,
    ) -> Option<(u32, u32)> {
        if physical_w == 0 || physical_h == 0 || px >= physical_w || py >= physical_h {
            return None;
        }
        let mapped = match self {
            Self::Deg0 => (px, py),
            Self::Deg90Cw => (py, physical_w - 1 - px),
            Self::Deg180 => (physical_w - 1 - px, physical_h - 1 - py),
            Self::Deg270Cw => (physical_h - 1 - py, px),
        };
        Some(mapped)
    }
}

/// Resolves the physical panel rotation from SMBIOS product name, physical GOP resolution,
/// and optional manual TOML `rotation` override.
#[must_use]
pub fn detect_panel_rotation(
    smbios_product: Option<&str>,
    physical_w: u32,
    physical_h: u32,
    override_setting: RotationSetting,
) -> PanelRotation {
    if let Some(explicit) = PanelRotation::from_override(override_setting) {
        return explicit;
    }

    // Landscape displays (external monitors, docked HDMI/DP, QEMU GOP) render directly at 0 deg.
    if physical_w >= physical_h {
        return PanelRotation::Deg0;
    }

    // Portrait physical panel (e.g. Steam Deck 800x1280 LCD/OLED internal display).
    if let Some(product) = smbios_product {
        if contains_ascii_case_insensitive(product, "galileo") {
            return STEAM_DECK_OLED_DEFAULT_ROTATION;
        }
        if contains_ascii_case_insensitive(product, "jupiter") {
            return STEAM_DECK_LCD_DEFAULT_ROTATION;
        }
    }

    GENERIC_PORTRAIT_DEFAULT_ROTATION
}

/// Rotates a logical RGBA8888 [`FrameSurface`] into physical GOP orientation.
#[must_use]
pub fn rotate_surface(logical: &FrameSurface, rotation: PanelRotation) -> Option<FrameSurface> {
    if rotation == PanelRotation::Deg0 {
        return Some(logical.clone());
    }
    let lw = logical.width();
    let lh = logical.height();
    let (pw, ph) = rotation.physical_dimensions(lw, lh);
    let mut physical = FrameSurface::try_new(pw, ph)?;

    let src = logical.pixels();
    let dst = physical.pixels_mut();
    let src_stride = (lw as usize) * 4;
    let dst_stride = (pw as usize) * 4;

    for ly in 0..lh {
        let src_row = (ly as usize) * src_stride;
        for lx in 0..lw {
            let (px, py) = rotation.map_logical_to_physical(lx, ly, pw, ph)?;
            let src_off = src_row + (lx as usize) * 4;
            let dst_off = (py as usize) * dst_stride + (px as usize) * 4;
            dst[dst_off..dst_off + 4].copy_from_slice(&src[src_off..src_off + 4]);
        }
    }

    Some(physical)
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}
