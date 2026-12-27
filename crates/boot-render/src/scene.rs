use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Default logical horizontal resolution matching Steam Deck's landscape viewport.
pub const DEFAULT_WIDTH: u32 = 1280;

/// Default logical vertical resolution matching Steam Deck's landscape viewport.
pub const DEFAULT_HEIGHT: u32 = 800;

/// Logical expansion (in 1280x800 design units) of the selected-card highlight halo.
#[cfg_attr(
    not(any(feature = "backend-tiny-skia", feature = "backend-vello-cpu")),
    allow(dead_code)
)]
pub(crate) const CARD_HALO_EXPAND: f32 = 4.0;

/// Extra anti-aliasing / stroke pixel padding added beyond the scaled halo extent.
const CARD_DIRTY_AA_PAD: f32 = 2.0;

/// Category of a Boot Target, determining its vector icon in the Shared Render Core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootTargetKind {
    SteamOs,
    Windows,
    LinuxUki,
    FirmwareSetup,
}

/// Single Boot Target entry rendered as a rounded card in the Boot Manager menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootTargetItem {
    pub kind: BootTargetKind,
    pub label: String,
    pub subtitle: String,
    pub media_badge: String,
}

impl BootTargetItem {
    #[must_use]
    pub fn new(
        kind: BootTargetKind,
        label: impl Into<String>,
        subtitle: impl Into<String>,
        media_badge: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            label: label.into(),
            subtitle: subtitle.into(),
            media_badge: media_badge.into(),
        }
    }
}

/// Axis-aligned pixel rectangle updated during an interactive partial redraw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Immutable scene description consumed by all Shared Render Core backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootMenuScene {
    pub width: u32,
    pub height: u32,
    pub targets: Vec<BootTargetItem>,
    pub selected_index: usize,
    pub countdown_secs: Option<u8>,
}

/// Layout rectangle for a single Boot Target card in logical canvas coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
#[allow(dead_code)]
pub(crate) struct CardLayout {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub radius: f32,
}

impl BootMenuScene {
    #[must_use]
    pub fn new(
        width: u32,
        height: u32,
        targets: Vec<BootTargetItem>,
        selected_index: usize,
        countdown_secs: Option<u8>,
    ) -> Self {
        Self {
            width,
            height,
            targets,
            selected_index,
            countdown_secs,
        }
    }

    /// Canonical 1280x800 DeckBoot boot menu scene used for Milestone 0 backend
    /// benchmarking and cross-target pixel-identity verification.
    #[must_use]
    pub fn milestone0_benchmark() -> Self {
        Self::new(
            DEFAULT_WIDTH,
            DEFAULT_HEIGHT,
            vec![
                BootTargetItem::new(
                    BootTargetKind::SteamOs,
                    "SteamOS",
                    "NVMe · Host ESP · steamcl.efi",
                    "NVME",
                ),
                BootTargetItem::new(
                    BootTargetKind::Windows,
                    "Windows 11",
                    "NVMe · Host ESP · bootmgfw.efi",
                    "NVME",
                ),
                BootTargetItem::new(
                    BootTargetKind::LinuxUki,
                    "Arch Linux UKI",
                    "SD Card · /EFI/Linux/arch.efi",
                    "SD",
                ),
                BootTargetItem::new(
                    BootTargetKind::FirmwareSetup,
                    "UEFI Firmware Setup",
                    "Reboot into BIOS settings",
                    "BIOS",
                ),
            ],
            0,
            Some(5),
        )
    }

    /// Returns the logical card geometry for `index`, or `None` if out of bounds.
    #[must_use]
    pub(crate) fn card_layout(&self, index: usize) -> Option<CardLayout> {
        if index >= self.targets.len() {
            return None;
        }
        let scale_x = self.width as f32 / DEFAULT_WIDTH as f32;
        let scale_y = self.height as f32 / DEFAULT_HEIGHT as f32;

        let x = 96.0 * scale_x;
        let width = 1088.0 * scale_x;
        let height = 116.0 * scale_y;
        let gap = 20.0 * scale_y;
        let start_y = 148.0 * scale_y;
        let y = start_y + (index as f32) * (height + gap);
        let radius = 18.0 * scale_x.min(scale_y);

        Some(CardLayout {
            x,
            y,
            width,
            height,
            radius,
        })
    }

    /// Computes the integer pixel bounding box required to cleanly repaint card
    /// `index` (including anti-aliased strokes and the scaled selection highlight halo),
    /// clamped cleanly against inter-card spacing and frame bounds.
    #[must_use]
    pub fn card_dirty_rect(&self, index: usize) -> Option<DirtyRect> {
        let card = self.card_layout(index)?;
        let scale_x = self.width as f32 / DEFAULT_WIDTH as f32;
        let scale_y = self.height as f32 / DEFAULT_HEIGHT as f32;
        let uniform_scale = scale_x.min(scale_y);
        let height = 116.0 * scale_y;
        let gap = 20.0 * scale_y;
        let start_y = 148.0 * scale_y;

        let pad = CARD_HALO_EXPAND * uniform_scale + CARD_DIRTY_AA_PAD;

        let x0 = floor_u32((card.x - pad).max(0.0));
        let x1 = ceil_u32(card.x + card.width + pad).min(self.width);

        let mut y0 = floor_u32((card.y - pad).max(0.0));
        let mut y1 = ceil_u32(card.y + card.height + pad).min(self.height);

        let gap_midpoint_after = |idx: usize| -> u32 {
            let next_top = start_y + ((idx + 1) as f32) * (height + gap);
            ceil_u32(next_top - gap * 0.5)
        };

        if index > 0 {
            y0 = y0.max(gap_midpoint_after(index - 1));
        }
        if index + 1 < self.targets.len() {
            y1 = y1.min(gap_midpoint_after(index));
        }

        if x1 <= x0 || y1 <= y0 {
            return None;
        }

        Some(DirtyRect {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }
}

fn floor_u32(v: f32) -> u32 {
    if v <= 0.0 { 0 } else { v as u32 }
}

fn ceil_u32(v: f32) -> u32 {
    if v <= 0.0 {
        return 0;
    }
    let truncated = v as u32;
    if (truncated as f32) < v {
        truncated.saturating_add(1)
    } else {
        truncated
    }
}
