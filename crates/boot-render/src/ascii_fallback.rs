//! Zero-external-dependency ADR-0006 ASCII emergency menu renderer.
//!
//! Renders both pure text-console lines (UEFI `ConOut` / serial) and a bitmap-only
//! RGBA8888 framebuffer without requiring `tiny-skia`, external theme assets, or valid TOML.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::font::{draw_text_clipped, draw_text_scaled, fill_rect_solid, stroke_rect_solid};
use crate::rotation::{PanelRotation, rotate_surface};
use crate::{FrameSurface, RgbaColor};

/// Single Boot Target entry displayed in ASCII emergency fallback mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsciiEmergencyEntry {
    pub label: String,
    pub media_tag: String,
    pub file_path: String,
    pub bootnext_enabled: bool,
}

/// Complete view model for the built-in zero-dependency ASCII emergency menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsciiEmergencyMenu {
    pub version: String,
    pub fallback_reason: String,
    pub entries: Vec<AsciiEmergencyEntry>,
    pub selected_index: usize,
    pub status_line: Option<String>,
}

const ASCII_BG: RgbaColor = RgbaColor::new(14, 18, 24, 255);
const ASCII_HEADER_BG: RgbaColor = RgbaColor::new(214, 138, 20, 255);
const ASCII_HEADER_FG: RgbaColor = RgbaColor::new(16, 18, 22, 255);
const ASCII_REASON_BG: RgbaColor = RgbaColor::new(48, 24, 24, 255);
const ASCII_REASON_BORDER: RgbaColor = RgbaColor::new(224, 92, 92, 255);
const ASCII_ROW_SELECTED_BG: RgbaColor = RgbaColor::new(34, 68, 112, 255);
const ASCII_ROW_SELECTED_BORDER: RgbaColor = RgbaColor::new(112, 204, 255, 255);
const ASCII_ROW_UNSELECTED_BG: RgbaColor = RgbaColor::new(22, 28, 38, 255);
const ASCII_TEXT_PRIMARY: RgbaColor = RgbaColor::new(240, 246, 252, 255);
const ASCII_TEXT_MUTED: RgbaColor = RgbaColor::new(158, 174, 198, 255);
const ASCII_BADGE_BOOTNEXT: RgbaColor = RgbaColor::new(244, 196, 104, 255);
const ASCII_FOOTER_BG: RgbaColor = RgbaColor::new(20, 25, 34, 255);

const EMERGENCY_ACTION_HINT: &str =
    "[Up/Down] Select  [Enter] Boot  [R] Deep Scan  [B] BootNext  [F2] BIOS";

/// Renders the pure ASCII text representation for UEFI `ConOut` and serial console fallback.
#[must_use]
pub fn render_ascii_emergency_text(menu: &AsciiEmergencyMenu) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(String::from(
        "========================================================================",
    ));
    lines.push(format!(
        "DeckBoot v{} - ASCII EMERGENCY FALLBACK MODE",
        menu.version
    ));
    lines.push(String::from(
        "========================================================================",
    ));
    lines.push(format!("FALLBACK REASON: {}", menu.fallback_reason));
    lines.push(String::from(
        "External config/theme disabled. Auto-discovered Boot Targets:",
    ));
    lines.push(String::from(
        "------------------------------------------------------------------------",
    ));

    if menu.entries.is_empty() {
        lines.push(String::from(
            "  (No Boot Targets discovered - press [R] to run Deep Scan)",
        ));
    } else {
        for (idx, entry) in menu.entries.iter().enumerate() {
            let marker = if idx == menu.selected_index { ">" } else { " " };
            let bn = if entry.bootnext_enabled {
                "  [BootNext]"
            } else {
                ""
            };
            lines.push(format!(
                "{marker} [{}] {}  [{}]  {}{bn}",
                idx + 1,
                entry.label,
                entry.media_tag,
                entry.file_path
            ));
        }
    }

    lines.push(String::from(
        "------------------------------------------------------------------------",
    ));
    if let Some(status) = &menu.status_line {
        lines.push(format!("STATUS: {status}"));
    }
    lines.push(String::from(EMERGENCY_ACTION_HINT));
    lines
}

/// Hit-test the same visible row window used by the emergency renderer.
#[must_use]
pub fn ascii_row_hit_index(
    total: usize,
    selected: usize,
    w: u32,
    h: u32,
    x: u32,
    y: u32,
) -> Option<usize> {
    let large = w >= 1200 && h >= 720;
    let margin = if large { 36 } else { 16 };
    let (top, row, gap, footer, visible) = row_geometry(large, h);
    if x < margin || x >= w.saturating_sub(margin) || y < top || y >= h.saturating_sub(footer) {
        return None;
    }
    let offset = y - top;
    let slot = (offset / (row + gap)) as usize;
    let start = selected
        .min(total.saturating_sub(1))
        .saturating_add(1)
        .saturating_sub(visible);
    let index = start + slot;
    (slot < visible && index < total && offset % (row + gap) < row).then_some(index)
}

fn row_geometry(large: bool, h: u32) -> (u32, u32, u32, u32, usize) {
    let (top, row, gap, footer) = if large {
        (152, 64, 12, 76)
    } else {
        (78, 32, 6, 40)
    };
    let visible = (h.saturating_sub(footer + 16 + top) / (row + gap)).max(1) as usize;
    (top, row, gap, footer, visible)
}

/// Renders the zero-dependency ASCII emergency menu onto a logical `(logical_w, logical_h)`
/// RGBA8888 [`FrameSurface`] using only the built-in 8x8 ASCII bitmap font.
#[must_use]
pub fn render_ascii_emergency_surface(
    menu: &AsciiEmergencyMenu,
    logical_w: u32,
    logical_h: u32,
) -> Option<FrameSurface> {
    let mut surface = FrameSurface::try_new(logical_w, logical_h)?;
    surface.clear(ASCII_BG);

    let scale = if logical_w >= 1200 && logical_h >= 720 {
        2u32
    } else {
        1u32
    };
    let margin = if scale >= 2 { 36u32 } else { 16u32 };
    let content_w = logical_w.saturating_sub(margin.saturating_mul(2)).max(16);

    // 1. High-contrast amber warning header banner.
    let header_h = if scale >= 2 { 56u32 } else { 28u32 };
    fill_rect_solid(&mut surface, 0, 0, logical_w, header_h, ASCII_HEADER_BG);
    let header_title = format!(
        "DECKBOOT v{}  |  ASCII EMERGENCY FALLBACK MODE",
        menu.version
    );
    draw_text_clipped(
        &mut surface,
        margin as i32,
        ((header_h.saturating_sub(8 * scale)) / 2) as i32,
        content_w,
        scale,
        ASCII_HEADER_FG,
        &header_title,
    );

    // 2. Fallback reason callout box.
    let reason_y = header_h + (if scale >= 2 { 20 } else { 10 });
    let reason_h = if scale >= 2 { 52u32 } else { 28u32 };
    fill_rect_solid(
        &mut surface,
        margin,
        reason_y,
        content_w,
        reason_h,
        ASCII_REASON_BG,
    );
    stroke_rect_solid(
        &mut surface,
        margin,
        reason_y,
        content_w,
        reason_h,
        2,
        ASCII_REASON_BORDER,
    );
    let reason_line = format!("REASON: {}", menu.fallback_reason);
    draw_text_clipped(
        &mut surface,
        (margin + 14) as i32,
        (reason_y + reason_h.saturating_sub(8 * scale) / 2) as i32,
        content_w.saturating_sub(28),
        scale,
        ASCII_TEXT_PRIMARY,
        &reason_line,
    );

    // 3. Discovered Boot Targets list (windowed so large target counts never clip off-screen).
    let (list_top, row_h, row_gap, footer_h, max_visible) = row_geometry(scale >= 2, logical_h);

    if menu.entries.is_empty() {
        draw_text_clipped(
            &mut surface,
            margin as i32,
            (list_top + 16) as i32,
            content_w,
            scale,
            ASCII_TEXT_MUTED,
            "No Boot Targets discovered. Press [R] to run Deep Scan.",
        );
    } else {
        let clamped_sel = menu.selected_index.min(menu.entries.len() - 1);
        let window_start = if clamped_sel >= max_visible {
            clamped_sel + 1 - max_visible
        } else {
            0
        };
        let window_end = (window_start + max_visible).min(menu.entries.len());

        for (slot, idx) in (window_start..window_end).enumerate() {
            let entry = &menu.entries[idx];
            let selected = idx == clamped_sel;
            let ry = list_top + (slot as u32) * (row_h + row_gap);
            let row_bg = if selected {
                ASCII_ROW_SELECTED_BG
            } else {
                ASCII_ROW_UNSELECTED_BG
            };
            fill_rect_solid(&mut surface, margin, ry, content_w, row_h, row_bg);
            if selected {
                stroke_rect_solid(
                    &mut surface,
                    margin,
                    ry,
                    content_w,
                    row_h,
                    2,
                    ASCII_ROW_SELECTED_BORDER,
                );
            }

            let marker = if selected { ">" } else { " " };
            let bn = if entry.bootnext_enabled {
                " [BOOTNEXT]"
            } else {
                ""
            };
            let title_line = format!(
                "{marker} [{}] {}  [{}]{bn}",
                idx + 1,
                entry.label,
                entry.media_tag
            );
            let title_y = ry + (if scale >= 2 { 10 } else { 4 });
            draw_text_clipped(
                &mut surface,
                (margin + 14) as i32,
                title_y as i32,
                content_w.saturating_sub(28),
                scale,
                if selected {
                    ASCII_TEXT_PRIMARY
                } else {
                    ASCII_TEXT_MUTED
                },
                &title_line,
            );

            let path_scale = 1u32;
            let path_y = ry + (if scale >= 2 { 38 } else { 18 });
            let path_color = if entry.bootnext_enabled {
                ASCII_BADGE_BOOTNEXT
            } else {
                ASCII_TEXT_MUTED
            };
            draw_text_clipped(
                &mut surface,
                (margin + 46) as i32,
                path_y as i32,
                content_w.saturating_sub(60),
                path_scale,
                path_color,
                &entry.file_path,
            );
        }
    }

    // 4. Footer status & keybinding bar.
    let footer_y = logical_h.saturating_sub(footer_h);
    fill_rect_solid(
        &mut surface,
        0,
        footer_y,
        logical_w,
        footer_h,
        ASCII_FOOTER_BG,
    );
    fill_rect_solid(
        &mut surface,
        0,
        footer_y,
        logical_w,
        2,
        ASCII_ROW_SELECTED_BORDER,
    );

    if let Some(status) = &menu.status_line {
        draw_text_clipped(
            &mut surface,
            margin as i32,
            (footer_y + (if scale >= 2 { 12 } else { 6 })) as i32,
            content_w,
            1,
            ASCII_BADGE_BOOTNEXT,
            status,
        );
    }
    let hint_y = footer_y + (if scale >= 2 { 38 } else { 20 });
    let hint_scale = if logical_w >= 1160 { 2 } else { 1 };
    draw_text_scaled(
        &mut surface,
        margin as i32,
        hint_y as i32,
        hint_scale,
        ASCII_TEXT_PRIMARY,
        EMERGENCY_ACTION_HINT,
    );

    Some(surface)
}

/// Renders the zero-dependency ASCII emergency menu for a physical `(physical_w, physical_h)`
/// display, rotating automatically from the logical landscape canvas into physical coordinates.
#[must_use]
pub fn render_ascii_emergency_screen(
    menu: &AsciiEmergencyMenu,
    physical_w: u32,
    physical_h: u32,
    rotation: PanelRotation,
) -> Option<FrameSurface> {
    let (logical_w, logical_h) = rotation.logical_dimensions(physical_w, physical_h);
    let logical = render_ascii_emergency_surface(menu, logical_w, logical_h)?;
    rotate_surface(&logical, rotation)
}
