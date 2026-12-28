//! Dynamic graphical Boot Manager menu renderer built on the ADR-0004 locked
//! `tiny-skia` vector rasterizer plus crisp built-in ASCII bitmap typography.

use alloc::string::String;
use alloc::vec::Vec;

use boot_config::{ThemeColor, ThemeConfig};

use crate::scene::{BootTargetKind, DEFAULT_HEIGHT, DEFAULT_WIDTH};

#[cfg(feature = "backend-tiny-skia")]
use alloc::format;
#[cfg(feature = "backend-tiny-skia")]
use tiny_skia::PixmapMut;

#[cfg(feature = "backend-tiny-skia")]
use crate::backend_tiny_skia::TinySkiaPainter;
#[cfg(feature = "backend-tiny-skia")]
use crate::font::{draw_text_clipped, draw_text_scaled, measure_text_width};
#[cfg(feature = "backend-tiny-skia")]
use crate::painter::{PointF, RectF, VectorPainter, paint_target_icon};
#[cfg(feature = "backend-tiny-skia")]
use crate::rotation::{PanelRotation, rotate_surface};
#[cfg(feature = "backend-tiny-skia")]
use crate::{FrameSurface, RenderError};

use crate::RgbaColor;

/// Default footer action hint bar displayed in the graphical Boot Manager menu.
pub const DEFAULT_ACTION_BAR: &str =
    "[Up/Down] Select  [Enter] Boot  [R] Scan  [B] BootNext  [F2] BIOS";

/// Visual theme colors resolved from `boot_config::ThemeConfig`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuTheme {
    pub background_top: RgbaColor,
    pub background_bottom: RgbaColor,
    pub card_bg: RgbaColor,
    pub card_selected_bg: RgbaColor,
    pub accent: RgbaColor,
    pub text_primary: RgbaColor,
    pub text_secondary: RgbaColor,
    pub banner_warning: RgbaColor,
    pub banner_error: RgbaColor,
}

impl MenuTheme {
    #[must_use]
    pub const fn from_theme_color(c: ThemeColor, a: u8) -> RgbaColor {
        RgbaColor::new(c.r, c.g, c.b, a)
    }

    /// Converts a validated `boot_config::ThemeConfig` into rendering RGBA colors.
    #[must_use]
    pub const fn from_config(cfg: &ThemeConfig) -> Self {
        Self {
            background_top: Self::from_theme_color(cfg.background_top, 255),
            background_bottom: Self::from_theme_color(cfg.background_bottom, 255),
            card_bg: Self::from_theme_color(cfg.card_bg, 232),
            card_selected_bg: Self::from_theme_color(cfg.card_selected_bg, 255),
            accent: Self::from_theme_color(cfg.accent, 255),
            text_primary: Self::from_theme_color(cfg.text_primary, 255),
            text_secondary: Self::from_theme_color(cfg.text_secondary, 225),
            banner_warning: Self::from_theme_color(cfg.banner_warning, 255),
            banner_error: Self::from_theme_color(cfg.banner_error, 255),
        }
    }
}

impl Default for MenuTheme {
    fn default() -> Self {
        Self::from_config(&ThemeConfig::default())
    }
}

/// Severity of the top status/notification banner in the Boot Manager UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerLevel {
    Info,
    Warning,
    Error,
}

/// Optional status, warning, or error banner rendered above the Boot Target list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuBanner {
    pub level: BannerLevel,
    pub text: String,
}

/// Single dynamic Boot Target card displayed in the graphical menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuEntryView {
    pub kind: BootTargetKind,
    pub label: String,
    pub subtitle: String,
    pub media_badge: String,
    pub bootnext_enabled: bool,
    pub is_default: bool,
}

/// Complete immutable view model consumed by the graphical Boot Manager renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuView {
    pub title: String,
    pub subtitle: String,
    pub version: String,
    pub entries: Vec<MenuEntryView>,
    pub selected_index: usize,
    pub countdown_secs: Option<u16>,
    pub banner: Option<MenuBanner>,
    pub status_hint: Option<String>,
    pub action_bar: String,
    pub theme: MenuTheme,
}

/// Maximum number of target cards shown simultaneously before scrolling the card window.
const MAX_VISIBLE_CARDS: usize = 4;

fn visible_window(total: usize, selected: usize) -> (usize, usize) {
    if total == 0 {
        return (0, 0);
    }
    let clamped = selected.min(total - 1);
    let start = if clamped >= MAX_VISIBLE_CARDS {
        clamped + 1 - MAX_VISIBLE_CARDS
    } else {
        0
    };
    let end = (start + MAX_VISIBLE_CARDS).min(total);
    (start, end)
}

/// Hit-tests logical `(lx, ly)` coordinates (e.g. rotated touchscreen tap) against visible
/// Boot Target cards, returning the matching entry index if hit.
#[must_use]
pub fn card_hit_index(
    view: &MenuView,
    logical_w: u32,
    logical_h: u32,
    lx: u32,
    ly: u32,
) -> Option<usize> {
    if view.entries.is_empty() || logical_w == 0 || logical_h == 0 {
        return None;
    }
    let sx = logical_w as f32 / DEFAULT_WIDTH as f32;
    let sy = logical_h as f32 / DEFAULT_HEIGHT as f32;
    let has_banner = view.banner.is_some();
    let start_y = if has_banner { 184.0 } else { 140.0 } * sy;
    let card_x = 88.0 * sx;
    let card_w = 1104.0 * sx;
    let card_h = if has_banner { 104.0 } else { 114.0 } * sy;
    let gap = 16.0 * sy;

    let (win_start, win_end) = visible_window(view.entries.len(), view.selected_index);
    let fx = lx as f32;
    let fy = ly as f32;
    if fx < card_x || fx > card_x + card_w {
        return None;
    }
    for (slot, entry_idx) in (win_start..win_end).enumerate() {
        let top = start_y + (slot as f32) * (card_h + gap);
        if fy >= top && fy <= top + card_h {
            return Some(entry_idx);
        }
    }
    None
}

/// Renders the dynamic graphical Boot Manager menu into `surface` using the locked
/// `tiny-skia` rasterizer and crisp built-in ASCII bitmap text overlay.
#[cfg(feature = "backend-tiny-skia")]
pub fn render_graphical_menu(
    view: &MenuView,
    surface: &mut FrameSurface,
) -> Result<(), RenderError> {
    if !view.entries.is_empty() && view.selected_index >= view.entries.len() {
        return Err(RenderError::SelectedIndexOutOfBounds);
    }

    let w = surface.width();
    let h = surface.height();
    let sx = w as f32 / DEFAULT_WIDTH as f32;
    let sy = h as f32 / DEFAULT_HEIGHT as f32;
    let s = sx.min(sy);
    let has_banner = view.banner.is_some();

    // Pass 1: Anti-aliased vector shapes (background, header, banner, target cards, icons, footer).
    {
        let pixmap = PixmapMut::from_bytes(surface.pixels_mut(), w, h)
            .ok_or(RenderError::BackendAllocationFailed)?;
        let mut painter = TinySkiaPainter::new(pixmap, None);

        paint_menu_background(&mut painter, view, w as f32, h as f32, sx, sy, s);
        paint_menu_header(&mut painter, view, sx, sy, s);
        if let Some(banner) = &view.banner {
            paint_menu_banner(&mut painter, view, banner, sx, sy, s);
        }
        paint_menu_cards(&mut painter, view, has_banner, sx, sy, s);
        paint_menu_footer(&mut painter, view, sx, sy, s);
    }

    // Pass 2: Crisp built-in 8x8 scaled ASCII bitmap text overlay so every title, path,
    // BootNext tag, countdown, banner, and action hint is legible in UEFI and host previews.
    draw_menu_text_overlay(surface, view, has_banner, sx, sy, s);

    Ok(())
}

/// Renders the graphical Boot Manager menu onto a logical canvas derived from
/// `(physical_w, physical_h, rotation)` and returns the rotated physical RGBA8888 [`FrameSurface`].
#[cfg(feature = "backend-tiny-skia")]
pub fn render_graphical_menu_for_physical(
    view: &MenuView,
    physical_w: u32,
    physical_h: u32,
    rotation: PanelRotation,
) -> Result<FrameSurface, RenderError> {
    let (logical_w, logical_h) = rotation.logical_dimensions(physical_w, physical_h);
    let mut logical =
        FrameSurface::try_new(logical_w, logical_h).ok_or(RenderError::BackendAllocationFailed)?;
    render_graphical_menu(view, &mut logical)?;
    rotate_surface(&logical, rotation).ok_or(RenderError::BackendAllocationFailed)
}

#[cfg(feature = "backend-tiny-skia")]
fn paint_menu_background(
    painter: &mut impl VectorPainter,
    view: &MenuView,
    w: f32,
    h: f32,
    sx: f32,
    sy: f32,
    s: f32,
) {
    painter.fill_linear_gradient_rect(
        RectF::new(0.0, 0.0, w, h),
        PointF::new(0.0, 0.0),
        PointF::new(w, h),
        view.theme.background_top,
        view.theme.background_bottom,
    );

    let a = view.theme.accent;
    painter.fill_circle(
        1128.0 * sx,
        104.0 * sy,
        240.0 * s,
        RgbaColor::new(a.r, a.g, a.b, 22),
    );
    painter.fill_circle(
        1128.0 * sx,
        104.0 * sy,
        146.0 * s,
        RgbaColor::new(a.r, a.g, a.b, 16),
    );
    painter.fill_circle(
        148.0 * sx,
        708.0 * sy,
        250.0 * s,
        RgbaColor::new(a.r, a.g, a.b, 18),
    );
}

#[cfg(feature = "backend-tiny-skia")]
fn paint_menu_header(painter: &mut impl VectorPainter, view: &MenuView, sx: f32, sy: f32, s: f32) {
    let badge = RectF::new(88.0 * sx, 38.0 * sy, 56.0 * s, 56.0 * s);
    painter.fill_linear_gradient_rounded_rect(
        badge,
        14.0 * s,
        PointF::new(badge.x, badge.y),
        PointF::new(badge.x + badge.width, badge.y + badge.height),
        view.theme.card_selected_bg,
        view.theme.background_top,
    );
    painter.stroke_rounded_rect(badge, 14.0 * s, 1.8 * s, view.theme.accent);

    let ecx = badge.x + badge.width * 0.5;
    let ecy = badge.y + badge.height * 0.5;
    painter.stroke_circle(ecx - 2.0 * s, ecy, 15.0 * s, 2.4 * s, view.theme.accent);
    let arrow = [
        PointF::new(ecx - 5.0 * s, ecy - 8.5 * s),
        PointF::new(ecx + 10.0 * s, ecy),
        PointF::new(ecx - 5.0 * s, ecy + 8.5 * s),
    ];
    painter.fill_polygon(&arrow, view.theme.text_primary);

    // Right status / countdown pill.
    let pill = RectF::new(920.0 * sx, 42.0 * sy, 272.0 * sx, 46.0 * sy);
    painter.fill_rounded_rect(pill, 23.0 * s, RgbaColor::new(20, 30, 48, 224));
    let pill_stroke = if view.countdown_secs.is_some() {
        view.theme.accent
    } else {
        RgbaColor::new(94, 118, 156, 170)
    };
    painter.stroke_rounded_rect(pill, 23.0 * s, 1.5 * s, pill_stroke);
    painter.fill_circle(
        pill.x + 22.0 * sx,
        pill.y + pill.height * 0.5,
        5.0 * s,
        pill_stroke,
    );
}

#[cfg(feature = "backend-tiny-skia")]
fn paint_menu_banner(
    painter: &mut impl VectorPainter,
    view: &MenuView,
    banner: &MenuBanner,
    sx: f32,
    sy: f32,
    s: f32,
) {
    let rect = RectF::new(88.0 * sx, 114.0 * sy, 1104.0 * sx, 48.0 * sy);
    let (bg, border) = match banner.level {
        BannerLevel::Info => (
            RgbaColor::new(24, 42, 68, 230),
            RgbaColor::new(
                view.theme.accent.r,
                view.theme.accent.g,
                view.theme.accent.b,
                210,
            ),
        ),
        BannerLevel::Warning => (RgbaColor::new(62, 48, 20, 235), view.theme.banner_warning),
        BannerLevel::Error => (RgbaColor::new(68, 24, 28, 240), view.theme.banner_error),
    };
    painter.fill_rounded_rect(rect, 12.0 * s, bg);
    painter.stroke_rounded_rect(rect, 12.0 * s, 1.6 * s, border);
    painter.fill_rounded_rect(
        RectF::new(rect.x + 12.0 * sx, rect.y + 10.0 * sy, 5.0 * sx, 28.0 * sy),
        2.5 * s,
        border,
    );
}

#[cfg(feature = "backend-tiny-skia")]
fn paint_menu_cards(
    painter: &mut impl VectorPainter,
    view: &MenuView,
    has_banner: bool,
    sx: f32,
    sy: f32,
    s: f32,
) {
    let start_y = if has_banner { 184.0 } else { 140.0 } * sy;
    let card_x = 88.0 * sx;
    let card_w = 1104.0 * sx;
    let card_h = if has_banner { 104.0 } else { 114.0 } * sy;
    let gap = 16.0 * sy;
    let radius = 16.0 * s;

    if view.entries.is_empty() {
        let empty_rect = RectF::new(card_x, start_y, card_w, 128.0 * sy);
        painter.fill_rounded_rect(empty_rect, radius, view.theme.card_bg);
        painter.stroke_rounded_rect(
            empty_rect,
            radius,
            1.5 * s,
            RgbaColor::new(96, 118, 152, 165),
        );
        return;
    }

    let (win_start, win_end) = visible_window(view.entries.len(), view.selected_index);
    for (slot, idx) in (win_start..win_end).enumerate() {
        let entry = &view.entries[idx];
        let selected = idx == view.selected_index;
        let rect = RectF::new(
            card_x,
            start_y + (slot as f32) * (card_h + gap),
            card_w,
            card_h,
        );

        if selected {
            let accent = view.theme.accent;
            painter.fill_rounded_rect(
                rect.expand(4.0 * s),
                radius + 4.0 * s,
                RgbaColor::new(accent.r, accent.g, accent.b, 38),
            );
            painter.fill_linear_gradient_rounded_rect(
                rect,
                radius,
                PointF::new(rect.x, rect.y),
                PointF::new(rect.x + rect.width, rect.y + rect.height),
                view.theme.card_selected_bg,
                view.theme.card_bg,
            );
            painter.stroke_rounded_rect(rect, radius, 2.5 * s, accent);
            painter.fill_rounded_rect(
                RectF::new(
                    rect.x + 14.0 * sx,
                    rect.y + 20.0 * sy,
                    6.0 * sx,
                    card_h - 40.0 * sy,
                ),
                3.0 * s,
                accent,
            );
        } else {
            painter.fill_rounded_rect(rect, radius, view.theme.card_bg);
            painter.stroke_rounded_rect(rect, radius, 1.4 * s, RgbaColor::new(76, 98, 132, 155));
        }

        // Vector OS icon container.
        let icon_dim = 66.0 * s;
        let icon_rect = RectF::new(
            rect.x + 34.0 * sx,
            rect.y + (rect.height - icon_dim) * 0.5,
            icon_dim,
            icon_dim,
        );
        painter.fill_rounded_rect(
            icon_rect,
            14.0 * s,
            if selected {
                RgbaColor::new(48, 78, 124, 240)
            } else {
                RgbaColor::new(32, 44, 68, 225)
            },
        );
        painter.stroke_rounded_rect(
            icon_rect,
            14.0 * s,
            1.2 * s,
            if selected {
                view.theme.accent
            } else {
                RgbaColor::new(84, 106, 142, 135)
            },
        );
        paint_target_icon(
            painter,
            entry.kind,
            icon_rect.x + icon_rect.width * 0.5,
            icon_rect.y + icon_rect.height * 0.5,
            s * 0.92,
            selected,
        );

        // Optional BootNext badge pill.
        if entry.bootnext_enabled {
            let bn_rect = RectF::new(
                rect.x + rect.width - 332.0 * sx,
                rect.y + (rect.height - 34.0 * sy) * 0.5,
                148.0 * sx,
                34.0 * sy,
            );
            painter.fill_rounded_rect(bn_rect, 17.0 * s, RgbaColor::new(78, 58, 18, 230));
            painter.stroke_rounded_rect(bn_rect, 17.0 * s, 1.4 * s, view.theme.banner_warning);
        }

        // Media badge pill (`INT` / `SD` / `EXT` / `BIOS`).
        let badge_rect = RectF::new(
            rect.x + rect.width - 170.0 * sx,
            rect.y + (rect.height - 34.0 * sy) * 0.5,
            96.0 * sx,
            34.0 * sy,
        );
        painter.fill_rounded_rect(
            badge_rect,
            17.0 * s,
            if selected {
                RgbaColor::new(56, 138, 220, 74)
            } else {
                RgbaColor::new(40, 54, 80, 185)
            },
        );
        painter.stroke_rounded_rect(
            badge_rect,
            17.0 * s,
            1.25 * s,
            if selected {
                view.theme.accent
            } else {
                RgbaColor::new(90, 112, 146, 140)
            },
        );

        // Right chevron.
        let chev_x = rect.x + rect.width - 42.0 * sx;
        let chev_y = rect.y + rect.height * 0.5;
        let chevron = [
            PointF::new(chev_x - 5.0 * s, chev_y - 9.0 * s),
            PointF::new(chev_x + 5.0 * s, chev_y),
            PointF::new(chev_x - 5.0 * s, chev_y + 9.0 * s),
        ];
        painter.stroke_polyline(
            &chevron,
            false,
            if selected { 2.8 * s } else { 1.8 * s },
            if selected {
                view.theme.accent
            } else {
                RgbaColor::new(112, 130, 160, 150)
            },
        );
    }
}

#[cfg(feature = "backend-tiny-skia")]
fn paint_menu_footer(painter: &mut impl VectorPainter, _view: &MenuView, sx: f32, sy: f32, s: f32) {
    painter.fill_rounded_rect(
        RectF::new(88.0 * sx, 696.0 * sy, 1104.0 * sx, 1.5 * sy),
        0.75 * s,
        RgbaColor::new(92, 114, 150, 110),
    );
}

#[cfg(feature = "backend-tiny-skia")]
fn draw_menu_text_overlay(
    surface: &mut FrameSurface,
    view: &MenuView,
    has_banner: bool,
    sx: f32,
    sy: f32,
    s: f32,
) {
    let title_scale = scale_bucket(3.0 * s, 2, 4);
    let body_scale = scale_bucket(2.0 * s, 1, 3);
    let small_scale = scale_bucket(1.5 * s, 1, 2);

    // Header title + version + subtitle.
    let header_x = (162.0 * sx) as i32;
    draw_text_clipped(
        surface,
        header_x,
        (40.0 * sy) as i32,
        (560.0 * sx) as u32,
        title_scale,
        view.theme.text_primary,
        &view.title,
    );
    let ver_tag = format!("v{}", view.version);
    let title_w = measure_text_width(&view.title, title_scale).min((560.0 * sx) as u32);
    draw_text_scaled(
        surface,
        header_x + title_w as i32 + (14.0 * sx) as i32,
        (46.0 * sy) as i32,
        small_scale,
        view.theme.accent,
        &ver_tag,
    );
    draw_text_clipped(
        surface,
        header_x,
        (74.0 * sy) as i32,
        (720.0 * sx) as u32,
        small_scale,
        view.theme.text_secondary,
        &view.subtitle,
    );

    // Right countdown / manual pill text.
    let pill_text = match view.countdown_secs {
        Some(secs) => format!("AUTO BOOT: {secs}s"),
        None => String::from("MANUAL SELECT"),
    };
    draw_text_clipped(
        surface,
        (956.0 * sx) as i32,
        (57.0 * sy) as i32,
        (224.0 * sx) as u32,
        body_scale,
        view.theme.text_primary,
        &pill_text,
    );

    // Optional status / warning / error banner text.
    if let Some(banner) = &view.banner {
        let banner_fg = match banner.level {
            BannerLevel::Info => view.theme.text_primary,
            BannerLevel::Warning => view.theme.banner_warning,
            BannerLevel::Error => view.theme.text_primary,
        };
        draw_text_clipped(
            surface,
            (116.0 * sx) as i32,
            (130.0 * sy) as i32,
            (1056.0 * sx) as u32,
            fit_scale(&banner.text, body_scale, (1056.0 * sx) as u32),
            banner_fg,
            &banner.text,
        );
    }

    // Boot Target cards text.
    let start_y = if has_banner { 184.0 } else { 140.0 } * sy;
    let card_x = 88.0 * sx;
    let card_w = 1104.0 * sx;
    let card_h = if has_banner { 104.0 } else { 114.0 } * sy;
    let gap = 16.0 * sy;

    if view.entries.is_empty() {
        draw_text_clipped(
            surface,
            (card_x + 36.0 * sx) as i32,
            (start_y + 44.0 * sy) as i32,
            (card_w - 72.0 * sx) as u32,
            body_scale,
            view.theme.text_primary,
            "No Boot Targets found - Press [R] to run Deep Scan",
        );
    } else {
        let (win_start, win_end) = visible_window(view.entries.len(), view.selected_index);
        for (slot, idx) in (win_start..win_end).enumerate() {
            let entry = &view.entries[idx];
            let selected = idx == view.selected_index;
            let top = start_y + (slot as f32) * (card_h + gap);
            let text_x = (card_x + 124.0 * sx) as i32;
            let right_reserve = if entry.bootnext_enabled { 352.0 } else { 196.0 };
            let text_max_w = ((card_w - (124.0 + right_reserve) * sx).max(80.0)) as u32;

            let label_text = if entry.is_default {
                format!("{} [DEFAULT]", entry.label)
            } else {
                entry.label.clone()
            };
            draw_text_clipped(
                surface,
                text_x,
                (top + 22.0 * sy) as i32,
                text_max_w,
                body_scale,
                if selected {
                    view.theme.text_primary
                } else {
                    RgbaColor::new(206, 218, 236, 245)
                },
                &label_text,
            );
            draw_text_clipped(
                surface,
                text_x,
                (top + 62.0 * sy) as i32,
                text_max_w,
                small_scale,
                view.theme.text_secondary,
                &entry.subtitle,
            );

            // BootNext badge label.
            if entry.bootnext_enabled {
                let bn_x = card_x + card_w - 332.0 * sx;
                let bn_w = 148.0 * sx;
                let bn_text = "BOOTNEXT";
                let tw = measure_text_width(bn_text, small_scale) as f32;
                draw_text_scaled(
                    surface,
                    (bn_x + (bn_w - tw).max(4.0) * 0.5) as i32,
                    (top + (card_h - (8 * small_scale) as f32) * 0.5) as i32,
                    small_scale,
                    view.theme.banner_warning,
                    bn_text,
                );
            }

            // Media badge label (`INT` / `SD` / `EXT`).
            let badge_x = card_x + card_w - 170.0 * sx;
            let badge_w = 96.0 * sx;
            let mw = measure_text_width(&entry.media_badge, small_scale) as f32;
            draw_text_clipped(
                surface,
                (badge_x + (badge_w - mw).max(4.0) * 0.5) as i32,
                (top + (card_h - (8 * small_scale) as f32) * 0.5) as i32,
                (badge_w - 8.0) as u32,
                small_scale,
                if selected {
                    view.theme.text_primary
                } else {
                    view.theme.text_secondary
                },
                &entry.media_badge,
            );
        }

        if view.entries.len() > MAX_VISIBLE_CARDS {
            let page_hint = format!("Target {}/{}", view.selected_index + 1, view.entries.len());
            draw_text_scaled(
                surface,
                (1032.0 * sx) as i32,
                (672.0 * sy) as i32,
                small_scale,
                view.theme.text_secondary,
                &page_hint,
            );
        }
    }

    // Footer action bar & optional panel/scan status hint.
    draw_text_clipped(
        surface,
        (88.0 * sx) as i32,
        (718.0 * sy) as i32,
        (1104.0 * sx) as u32,
        fit_scale(&view.action_bar, body_scale, (1104.0 * sx) as u32),
        view.theme.text_primary,
        &view.action_bar,
    );
    if let Some(hint) = &view.status_hint {
        draw_text_clipped(
            surface,
            (88.0 * sx) as i32,
            (754.0 * sy) as i32,
            (1104.0 * sx) as u32,
            small_scale,
            view.theme.text_secondary,
            hint,
        );
    }
}

#[cfg(feature = "backend-tiny-skia")]
fn scale_bucket(raw: f32, min: u32, max: u32) -> u32 {
    let rounded = (raw + 0.25) as u32;
    rounded.clamp(min, max)
}

#[cfg(feature = "backend-tiny-skia")]
fn fit_scale(text: &str, preferred: u32, width: u32) -> u32 {
    (width / measure_text_width(text, 1).max(1)).clamp(1, preferred)
}
