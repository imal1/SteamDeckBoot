use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::font::{GLYPH_HEIGHT, GLYPH_WIDTH, glyph};
use crate::orientation::{
    CORNER_BL_BLUE, CORNER_BR_YELLOW, CORNER_TL_RED, CORNER_TR_GREEN, Rgb, Rotation,
};

/// Background slate color for the diagnostic orientation screen.
pub const BG_COLOR: Rgb = Rgb::new(0x10, 0x16, 0x20);
const FRAME_COLOR: Rgb = Rgb::new(0x37, 0x47, 0x5E);
const PANEL_BG: Rgb = Rgb::new(0x16, 0x1F, 0x2E);
const PANEL_BORDER: Rgb = Rgb::new(0x4C, 0x66, 0x8A);
const DIVIDER_COLOR: Rgb = Rgb::new(0x2E, 0x40, 0x5B);
const TEXT_PRIMARY: Rgb = Rgb::new(0xF1, 0xF5, 0xF9);
const TEXT_ACCENT: Rgb = Rgb::new(0x38, 0xBD, 0xF8);
const TEXT_EVENT: Rgb = Rgb::new(0x86, 0xEF, 0xAC);
const TEXT_DARK: Rgb = Rgb::new(0x11, 0x18, 0x27);
const CUE_BG: Rgb = Rgb::new(0x1E, 0x29, 0x3B);
const CUE_FG: Rgb = Rgb::new(0xFB, 0xBF, 0x24);

/// Pixel-format-independent RGB diagnostic canvas ready for GOP blitting or direct FB writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<Rgb>,
}

impl Canvas {
    #[must_use]
    pub fn new(width: usize, height: usize, fill: Rgb) -> Self {
        let len = width.saturating_mul(height);
        Self {
            width,
            height,
            pixels: vec![fill; len],
        }
    }

    #[must_use]
    pub const fn width(&self) -> usize {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> usize {
        self.height
    }

    #[must_use]
    pub fn pixels(&self) -> &[Rgb] {
        &self.pixels
    }

    #[must_use]
    pub fn pixel_at(&self, x: usize, y: usize) -> Option<Rgb> {
        if x >= self.width || y >= self.height {
            return None;
        }
        self.pixels.get(y * self.width + x).copied()
    }

    pub fn set_pixel(&mut self, x: usize, y: usize, color: Rgb) {
        if x < self.width && y < self.height {
            self.pixels[y * self.width + x] = color;
        }
    }

    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: Rgb) {
        let x_end = x.saturating_add(w).min(self.width);
        let y_end = y.saturating_add(h).min(self.height);
        for py in y..y_end {
            let row = py * self.width;
            for px in x..x_end {
                self.pixels[row + px] = color;
            }
        }
    }

    pub fn stroke_rect(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        thickness: usize,
        color: Rgb,
    ) {
        if w == 0 || h == 0 || thickness == 0 {
            return;
        }
        let t = thickness.min(w).min(h);
        self.fill_rect(x, y, w, t, color);
        self.fill_rect(x, y + h - t, w, t, color);
        self.fill_rect(x, y, t, h, color);
        self.fill_rect(x + w - t, y, t, h, color);
    }

    pub fn draw_text(&mut self, x: usize, y: usize, text: &str, scale: usize, color: Rgb) {
        let scale = scale.max(1);
        let step = GLYPH_WIDTH * scale;
        for (idx, ch) in text.chars().enumerate() {
            let gx = x.saturating_add(idx.saturating_mul(step));
            if gx >= self.width {
                break;
            }
            let bits = glyph(ch);
            for (row, &mask) in bits.iter().enumerate() {
                for col in 0..GLYPH_WIDTH {
                    if (mask & (0x80 >> col)) != 0 {
                        self.fill_rect(gx + col * scale, y + row * scale, scale, scale, color);
                    }
                }
            }
        }
    }

    pub fn draw_rotated_text(
        &mut self,
        rotation: Rotation,
        lx: usize,
        ly: usize,
        text: &str,
        scale: usize,
        color: Rgb,
    ) {
        let scale = scale.max(1);
        let step = GLYPH_WIDTH * scale;
        for (idx, ch) in text.chars().enumerate() {
            let char_lx = lx.saturating_add(idx.saturating_mul(step));
            let bits = glyph(ch);
            for (row, &mask) in bits.iter().enumerate() {
                for col in 0..GLYPH_WIDTH {
                    if (mask & (0x80 >> col)) != 0 {
                        for sy in 0..scale {
                            for sx in 0..scale {
                                if let Some((rx, ry)) = rotation.map_logical_to_raw(
                                    char_lx + col * scale + sx,
                                    ly + row * scale + sy,
                                    self.width,
                                    self.height,
                                ) {
                                    self.set_pixel(rx, ry, color);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn fill_rotated_rect(
        &mut self,
        rotation: Rotation,
        lx: usize,
        ly: usize,
        w: usize,
        h: usize,
        color: Rgb,
    ) {
        for py in 0..h {
            for px in 0..w {
                if let Some((rx, ry)) =
                    rotation.map_logical_to_raw(lx + px, ly + py, self.width, self.height)
                {
                    self.set_pixel(rx, ry, color);
                }
            }
        }
    }
}

/// Deterministic sample coordinates inside each of the four solid corner markers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CornerSamplePoints {
    pub tl: (usize, usize),
    pub tr: (usize, usize),
    pub bl: (usize, usize),
    pub br: (usize, usize),
}

/// Deterministic sample points inside the four solid corner markers (`TL`, `TR`, `BL`, `BR`).
#[must_use]
pub fn corner_sample_points(width: usize, height: usize) -> CornerSamplePoints {
    let inset_x = 5.min(width.saturating_sub(1));
    let inset_y = 5.min(height.saturating_sub(1));
    let right_x = width.saturating_sub(1).saturating_sub(inset_x);
    let bottom_y = height.saturating_sub(1).saturating_sub(inset_y);
    CornerSamplePoints {
        tl: (inset_x, inset_y),
        tr: (right_x, inset_y),
        bl: (inset_x, bottom_y),
        br: (right_x, bottom_y),
    }
}

/// Renders the full read-only diagnostic orientation test pattern and live info/event panel.
#[must_use]
pub fn render_orientation_pattern(
    width: usize,
    height: usize,
    info_lines: &[String],
    event_lines: &[String],
) -> Canvas {
    let mut canvas = Canvas::new(width, height, BG_COLOR);
    if width < 64 || height < 64 {
        return canvas;
    }

    // 1. Exact framebuffer bounds frame (2px) so overscan/clipping is immediately visible.
    canvas.stroke_rect(0, 0, width, height, 2, FRAME_COLOR);

    // 2. Four color-coded corner blocks with explicit raw coordinate & color labels.
    let corner_w = (width / 6).clamp(52, 136).min(width / 3);
    let corner_h = (height / 6).clamp(42, 108).min(height / 3);
    let corner_scale = if corner_w >= 112 && corner_h >= 76 {
        2
    } else {
        1
    };

    draw_corner_marker(
        &mut canvas,
        2,
        2,
        corner_w,
        corner_h,
        CORNER_TL_RED,
        TEXT_PRIMARY,
        "TL",
        "(0,0) RED",
        corner_scale,
    );
    draw_corner_marker(
        &mut canvas,
        width.saturating_sub(2 + corner_w),
        2,
        corner_w,
        corner_h,
        CORNER_TR_GREEN,
        TEXT_PRIMARY,
        "TR",
        "(W,0) GRN",
        corner_scale,
    );
    draw_corner_marker(
        &mut canvas,
        2,
        height.saturating_sub(2 + corner_h),
        corner_w,
        corner_h,
        CORNER_BL_BLUE,
        TEXT_PRIMARY,
        "BL",
        "(0,H) BLU",
        corner_scale,
    );
    draw_corner_marker(
        &mut canvas,
        width.saturating_sub(2 + corner_w),
        height.saturating_sub(2 + corner_h),
        corner_w,
        corner_h,
        CORNER_BR_YELLOW,
        TEXT_DARK,
        "BR",
        "(W,H) YEL",
        corner_scale,
    );

    // 3. Four-way rotated orientation banners along each edge.
    // Whichever banner reads upright to the human eye identifies the exact Rotation needed.
    let edge_scale = if width.min(height) >= 560 { 2 } else { 1 };
    draw_edge_orientation_cue(&mut canvas, Rotation::Deg0, "^ 0 DEG UPRIGHT ^", edge_scale);
    draw_edge_orientation_cue(
        &mut canvas,
        Rotation::Deg90Cw,
        "^ 90 CW UPRIGHT ^",
        edge_scale,
    );
    draw_edge_orientation_cue(&mut canvas, Rotation::Deg180, "^ 180 UPRIGHT ^", edge_scale);
    draw_edge_orientation_cue(
        &mut canvas,
        Rotation::Deg270Cw,
        "^ 270 CW UPRIGHT ^",
        edge_scale,
    );

    // 4. Center diagnostic panel safely inside corners & edge strips.
    let edge_band = 10 + GLYPH_HEIGHT * edge_scale + 16;
    let panel_x = edge_band.saturating_add(8);
    let panel_y = (2 + corner_h + 8).max(edge_band + 8);
    let panel_w = width.saturating_sub(panel_x.saturating_mul(2));
    let panel_h = height.saturating_sub(panel_y.saturating_mul(2));

    if panel_w >= 80 && panel_h >= 48 {
        canvas.fill_rect(panel_x, panel_y, panel_w, panel_h, PANEL_BG);
        canvas.stroke_rect(panel_x, panel_y, panel_w, panel_h, 2, PANEL_BORDER);

        let text_x = panel_x + 10;
        let max_cols = panel_w.saturating_sub(20) / GLYPH_WIDTH;
        let line_h = GLYPH_HEIGHT + 4;
        let mut cursor_y = panel_y + 10;
        let bottom_limit = panel_y + panel_h - 10;

        // Axis orientation hint line in raw framebuffer coordinates (+X right, +Y down).
        if cursor_y + line_h <= bottom_limit {
            draw_clipped_line(
                &mut canvas,
                text_x,
                cursor_y,
                "RAW AXES: +X -> RIGHT  |  +Y v DOWN  |  READ UPRIGHT EDGE LABEL",
                max_cols,
                TEXT_ACCENT,
            );
            cursor_y += line_h + 2;
        }

        // Reserve space at bottom of panel for live input echo lines.
        let reserved_event_lines = event_lines.len().clamp(3, 8);
        let event_section_h = (reserved_event_lines + 2) * line_h;
        let info_bottom = bottom_limit.saturating_sub(event_section_h);

        for line in info_lines {
            if cursor_y + line_h > info_bottom {
                break;
            }
            draw_clipped_line(&mut canvas, text_x, cursor_y, line, max_cols, TEXT_PRIMARY);
            cursor_y += line_h;
        }

        // Divider + live input echo section.
        let divider_y = info_bottom.max(cursor_y + 2);
        if divider_y + line_h * 2 <= bottom_limit {
            canvas.fill_rect(panel_x + 6, divider_y, panel_w - 12, 1, DIVIDER_COLOR);
            let mut ev_y = divider_y + 6;
            draw_clipped_line(
                &mut canvas,
                text_x,
                ev_y,
                "LIVE INPUT ECHO (Press ESC or Q to exit cleanly):",
                max_cols,
                CUE_FG,
            );
            ev_y += line_h;

            if event_lines.is_empty() {
                if ev_y + line_h <= bottom_limit {
                    draw_clipped_line(
                        &mut canvas,
                        text_x,
                        ev_y,
                        "(waiting for Input / InputEx / Pointer / Touch events...)",
                        max_cols,
                        TEXT_PRIMARY,
                    );
                }
            } else {
                for line in event_lines {
                    if ev_y + line_h > bottom_limit {
                        break;
                    }
                    draw_clipped_line(&mut canvas, text_x, ev_y, line, max_cols, TEXT_EVENT);
                    ev_y += line_h;
                }
            }
        }
    }

    canvas
}

#[allow(clippy::too_many_arguments)]
fn draw_corner_marker(
    canvas: &mut Canvas,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    bg: Rgb,
    fg: Rgb,
    title: &str,
    subtitle: &str,
    title_scale: usize,
) {
    canvas.fill_rect(x, y, w, h, bg);
    // Keep the outer 10px band clean solid marker color for deterministic verification;
    // draw labels starting at +10px inset.
    let title_x = x + 10;
    let title_y = y + 10;
    canvas.draw_text(title_x, title_y, title, title_scale, fg);

    let sub_y = title_y + GLYPH_HEIGHT * title_scale + 4;
    if sub_y + GLYPH_HEIGHT <= y + h {
        let max_chars = w.saturating_sub(14) / GLYPH_WIDTH;
        draw_clipped_line(canvas, title_x, sub_y, subtitle, max_chars, fg);
    }
}

fn draw_edge_orientation_cue(canvas: &mut Canvas, rotation: Rotation, label: &str, scale: usize) {
    let (lw, _lh) = rotation.logical_dimensions(canvas.width, canvas.height);
    let text_w = label.len() * GLYPH_WIDTH * scale;
    let text_h = GLYPH_HEIGHT * scale;
    let pad_x = 6;
    let pad_y = 4;
    let box_w = text_w + pad_x * 2;
    let box_h = text_h + pad_y * 2;
    let lx = lw.saturating_sub(box_w) / 2;
    let ly = 8;

    canvas.fill_rotated_rect(rotation, lx, ly, box_w, box_h, CUE_BG);
    canvas.draw_rotated_text(rotation, lx + pad_x, ly + pad_y, label, scale, CUE_FG);
}

fn draw_clipped_line(
    canvas: &mut Canvas,
    x: usize,
    y: usize,
    line: &str,
    max_cols: usize,
    color: Rgb,
) {
    if max_cols == 0 {
        return;
    }
    let clipped: String = line.chars().take(max_cols).collect();
    canvas.draw_text(x, y, &clipped, 1, color);
}
