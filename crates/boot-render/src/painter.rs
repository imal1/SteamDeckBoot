use crate::RgbaColor;
use crate::scene::{
    BootMenuScene, BootTargetItem, BootTargetKind, CARD_HALO_EXPAND, DEFAULT_HEIGHT, DEFAULT_WIDTH,
};

#[derive(Debug, Clone, Copy)]
pub(crate) struct PointF {
    pub x: f32,
    pub y: f32,
}

impl PointF {
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RectF {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl RectF {
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub fn expand(self, delta: f32) -> Self {
        Self {
            x: self.x - delta,
            y: self.y - delta,
            width: self.width + 2.0 * delta,
            height: self.height + 2.0 * delta,
        }
    }
}

/// Internal vector drawing interface implemented by every candidate 2D backend
/// (`tiny-skia`, `vello_cpu`) so both rasterize the exact same scene geometry.
pub(crate) trait VectorPainter {
    fn fill_linear_gradient_rect(
        &mut self,
        rect: RectF,
        start: PointF,
        end: PointF,
        c0: RgbaColor,
        c1: RgbaColor,
    );

    fn fill_linear_gradient_rounded_rect(
        &mut self,
        rect: RectF,
        radius: f32,
        start: PointF,
        end: PointF,
        c0: RgbaColor,
        c1: RgbaColor,
    );

    fn fill_rounded_rect(&mut self, rect: RectF, radius: f32, color: RgbaColor);

    fn stroke_rounded_rect(
        &mut self,
        rect: RectF,
        radius: f32,
        stroke_width: f32,
        color: RgbaColor,
    );

    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: RgbaColor);

    fn stroke_circle(&mut self, cx: f32, cy: f32, radius: f32, stroke_width: f32, color: RgbaColor);

    fn fill_polygon(&mut self, points: &[PointF], color: RgbaColor);

    fn stroke_polyline(
        &mut self,
        points: &[PointF],
        closed: bool,
        stroke_width: f32,
        color: RgbaColor,
    );
}

pub(crate) fn paint_full_scene(painter: &mut impl VectorPainter, scene: &BootMenuScene) {
    paint_background(painter, scene);
    paint_header(painter, scene);
    for idx in 0..scene.targets.len() {
        paint_card(painter, scene, idx);
    }
    paint_footer(painter, scene);
}

pub(crate) fn paint_background(painter: &mut impl VectorPainter, scene: &BootMenuScene) {
    let w = scene.width as f32;
    let h = scene.height as f32;
    paint_background_gradient(painter, scene, RectF::new(0.0, 0.0, w, h));
    paint_background_accents(painter, scene);
}

pub(crate) fn paint_background_gradient(
    painter: &mut impl VectorPainter,
    scene: &BootMenuScene,
    bounds: RectF,
) {
    let w = scene.width as f32;
    let h = scene.height as f32;

    painter.fill_linear_gradient_rect(
        bounds,
        PointF::new(0.0, 0.0),
        PointF::new(w, h),
        RgbaColor::new(14, 19, 32, 255),
        RgbaColor::new(26, 38, 62, 255),
    );
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AccentCircle {
    pub cx: f32,
    pub cy: f32,
    pub radius: f32,
    pub color: RgbaColor,
}

pub(crate) fn background_accent_circles(scene: &BootMenuScene) -> [AccentCircle; 3] {
    let w = scene.width as f32;
    let h = scene.height as f32;
    let sx = w / DEFAULT_WIDTH as f32;
    let sy = h / DEFAULT_HEIGHT as f32;
    let s = sx.min(sy);
    [
        AccentCircle {
            cx: 1128.0 * sx,
            cy: 112.0 * sy,
            radius: 240.0 * s,
            color: RgbaColor::new(42, 118, 196, 26),
        },
        AccentCircle {
            cx: 1128.0 * sx,
            cy: 112.0 * sy,
            radius: 150.0 * s,
            color: RgbaColor::new(72, 158, 232, 20),
        },
        AccentCircle {
            cx: 152.0 * sx,
            cy: 704.0 * sy,
            radius: 260.0 * s,
            color: RgbaColor::new(72, 92, 188, 22),
        },
    ]
}

pub(crate) fn paint_background_accents(painter: &mut impl VectorPainter, scene: &BootMenuScene) {
    for circle in background_accent_circles(scene) {
        painter.fill_circle(circle.cx, circle.cy, circle.radius, circle.color);
    }
}

fn paint_header(painter: &mut impl VectorPainter, scene: &BootMenuScene) {
    let sx = scene.width as f32 / DEFAULT_WIDTH as f32;
    let sy = scene.height as f32 / DEFAULT_HEIGHT as f32;
    let s = sx.min(sy);

    // DeckBoot emblem badge
    let badge = RectF::new(96.0 * sx, 44.0 * sy, 56.0 * s, 56.0 * s);
    painter.fill_linear_gradient_rounded_rect(
        badge,
        14.0 * s,
        PointF::new(badge.x, badge.y),
        PointF::new(badge.x + badge.width, badge.y + badge.height),
        RgbaColor::new(36, 56, 92, 255),
        RgbaColor::new(24, 36, 60, 255),
    );
    painter.stroke_rounded_rect(badge, 14.0 * s, 1.5 * s, RgbaColor::new(92, 176, 255, 190));

    // Stylized split-disc + play chevron inside emblem
    let ecx = badge.x + badge.width * 0.5;
    let ecy = badge.y + badge.height * 0.5;
    painter.stroke_circle(
        ecx - 2.0 * s,
        ecy,
        15.0 * s,
        2.5 * s,
        RgbaColor::new(112, 204, 255, 255),
    );
    let arrow = [
        PointF::new(ecx - 5.0 * s, ecy - 8.5 * s),
        PointF::new(ecx + 10.0 * s, ecy),
        PointF::new(ecx - 5.0 * s, ecy + 8.5 * s),
    ];
    painter.fill_polygon(&arrow, RgbaColor::new(236, 246, 255, 255));

    // Title placeholder bar + version pill
    let tx = 170.0 * sx;
    painter.fill_rounded_rect(
        RectF::new(tx, 48.0 * sy, 188.0 * sx, 22.0 * sy),
        6.0 * s,
        RgbaColor::new(236, 243, 252, 255),
    );
    painter.fill_rounded_rect(
        RectF::new(tx + 202.0 * sx, 50.0 * sy, 74.0 * sx, 18.0 * sy),
        9.0 * s,
        RgbaColor::new(72, 162, 255, 58),
    );
    painter.fill_rounded_rect(
        RectF::new(tx + 216.0 * sx, 55.0 * sy, 46.0 * sx, 8.0 * sy),
        4.0 * s,
        RgbaColor::new(142, 210, 255, 230),
    );

    // Subtitle placeholder blocks
    let mut sub_x = tx;
    for seg_w in [86.0_f32, 62.0, 114.0] {
        painter.fill_rounded_rect(
            RectF::new(sub_x, 80.0 * sy, seg_w * sx, 10.0 * sy),
            5.0 * s,
            RgbaColor::new(148, 168, 198, 175),
        );
        sub_x += (seg_w + 10.0) * sx;
    }

    // Countdown status pill on the right
    if let Some(secs) = scene.countdown_secs {
        let pill = RectF::new(968.0 * sx, 50.0 * sy, 216.0 * sx, 44.0 * sy);
        painter.fill_rounded_rect(pill, 22.0 * s, RgbaColor::new(24, 34, 54, 215));
        painter.stroke_rounded_rect(pill, 22.0 * s, 1.5 * s, RgbaColor::new(88, 172, 255, 145));

        let ring_cx = pill.x + 24.0 * sx;
        let ring_cy = pill.y + pill.height * 0.5;
        painter.stroke_circle(
            ring_cx,
            ring_cy,
            10.0 * s,
            2.5 * s,
            RgbaColor::new(96, 192, 255, 255),
        );
        painter.fill_circle(
            ring_cx,
            ring_cy,
            3.5 * s,
            RgbaColor::new(236, 246, 255, 255),
        );

        let bar_w = (92.0 + (f32::from(secs.min(10)) * 4.0)).min(144.0);
        painter.fill_rounded_rect(
            RectF::new(
                pill.x + 48.0 * sx,
                pill.y + 17.0 * sy,
                bar_w * sx,
                10.0 * sy,
            ),
            5.0 * s,
            RgbaColor::new(204, 222, 245, 220),
        );
    }
}

pub(crate) fn paint_card(painter: &mut impl VectorPainter, scene: &BootMenuScene, index: usize) {
    let Some(layout) = scene.card_layout(index) else {
        return;
    };
    let Some(target) = scene.targets.get(index) else {
        return;
    };
    let selected = index == scene.selected_index;
    let sx = scene.width as f32 / DEFAULT_WIDTH as f32;
    let sy = scene.height as f32 / DEFAULT_HEIGHT as f32;
    let s = sx.min(sy);

    let card_rect = RectF::new(layout.x, layout.y, layout.width, layout.height);

    if selected {
        // Multi-layer anti-aliased selection highlight halo bounded by CARD_HALO_EXPAND * s
        painter.fill_rounded_rect(
            card_rect.expand(CARD_HALO_EXPAND * s),
            layout.radius + CARD_HALO_EXPAND * s,
            RgbaColor::new(72, 168, 255, 34),
        );
        painter.fill_rounded_rect(
            card_rect.expand(2.0 * s),
            layout.radius + 2.0 * s,
            RgbaColor::new(96, 192, 255, 58),
        );

        painter.fill_linear_gradient_rounded_rect(
            card_rect,
            layout.radius,
            PointF::new(card_rect.x, card_rect.y),
            PointF::new(
                card_rect.x + card_rect.width,
                card_rect.y + card_rect.height,
            ),
            RgbaColor::new(36, 56, 90, 255),
            RgbaColor::new(25, 39, 64, 255),
        );
        painter.stroke_rounded_rect(
            card_rect,
            layout.radius,
            2.5 * s,
            RgbaColor::new(104, 196, 255, 255),
        );

        // Left vertical active indicator bar
        painter.fill_rounded_rect(
            RectF::new(
                card_rect.x + 14.0 * sx,
                card_rect.y + 24.0 * sy,
                6.0 * sx,
                68.0 * sy,
            ),
            3.0 * s,
            RgbaColor::new(112, 212, 255, 255),
        );
    } else {
        painter.fill_rounded_rect(card_rect, layout.radius, RgbaColor::new(24, 33, 50, 226));
        painter.stroke_rounded_rect(
            card_rect,
            layout.radius,
            1.5 * s,
            RgbaColor::new(74, 94, 128, 150),
        );
    }

    // Vector icon container badge
    let icon_rect = RectF::new(
        card_rect.x + 36.0 * sx,
        card_rect.y + 22.0 * sy,
        72.0 * s,
        72.0 * s,
    );
    let icon_bg = if selected {
        RgbaColor::new(50, 80, 126, 240)
    } else {
        RgbaColor::new(32, 44, 68, 225)
    };
    let icon_stroke = if selected {
        RgbaColor::new(118, 200, 255, 200)
    } else {
        RgbaColor::new(82, 104, 138, 120)
    };
    painter.fill_rounded_rect(icon_rect, 16.0 * s, icon_bg);
    painter.stroke_rounded_rect(icon_rect, 16.0 * s, 1.25 * s, icon_stroke);

    paint_target_icon(
        painter,
        target.kind,
        icon_rect.x + icon_rect.width * 0.5,
        icon_rect.y + icon_rect.height * 0.5,
        s,
        selected,
    );

    // Text placeholder blocks for title and subtitle
    paint_card_text_placeholders(painter, card_rect, target, sx, sy, s, selected);

    // Media badge pill (NVME / SD / BIOS)
    let badge_rect = RectF::new(
        card_rect.x + card_rect.width - 176.0 * sx,
        card_rect.y + 40.0 * sy,
        92.0 * sx,
        36.0 * sy,
    );
    painter.fill_rounded_rect(
        badge_rect,
        18.0 * s,
        if selected {
            RgbaColor::new(66, 152, 242, 68)
        } else {
            RgbaColor::new(42, 56, 82, 170)
        },
    );
    painter.stroke_rounded_rect(
        badge_rect,
        18.0 * s,
        1.25 * s,
        if selected {
            RgbaColor::new(112, 198, 255, 200)
        } else {
            RgbaColor::new(88, 108, 140, 130)
        },
    );
    let badge_chars = target.media_badge.len().clamp(2, 6) as f32;
    let badge_bar_w = (badge_chars * 10.5).min(58.0) * sx;
    painter.fill_rounded_rect(
        RectF::new(
            badge_rect.x + (badge_rect.width - badge_bar_w) * 0.5,
            badge_rect.y + 13.0 * sy,
            badge_bar_w,
            10.0 * sy,
        ),
        5.0 * s,
        if selected {
            RgbaColor::new(222, 240, 255, 255)
        } else {
            RgbaColor::new(152, 172, 200, 200)
        },
    );

    // Right selection chevron vector path
    let chev_x = card_rect.x + card_rect.width - 48.0 * sx;
    let chev_y = card_rect.y + card_rect.height * 0.5;
    let chevron = [
        PointF::new(chev_x - 5.0 * s, chev_y - 10.0 * s),
        PointF::new(chev_x + 5.0 * s, chev_y),
        PointF::new(chev_x - 5.0 * s, chev_y + 10.0 * s),
    ];
    painter.stroke_polyline(
        &chevron,
        false,
        if selected { 3.0 * s } else { 2.0 * s },
        if selected {
            RgbaColor::new(124, 214, 255, 255)
        } else {
            RgbaColor::new(112, 130, 160, 150)
        },
    );
}

pub(crate) fn paint_target_icon(
    painter: &mut impl VectorPainter,
    kind: BootTargetKind,
    cx: f32,
    cy: f32,
    s: f32,
    selected: bool,
) {
    let fg = if selected {
        RgbaColor::new(236, 246, 255, 255)
    } else {
        RgbaColor::new(186, 204, 228, 235)
    };
    let accent = if selected {
        RgbaColor::new(108, 204, 255, 255)
    } else {
        RgbaColor::new(110, 156, 208, 220)
    };

    match kind {
        BootTargetKind::SteamOs => {
            // Stylized Steam/Deck emblem: outer ring + linked crank arm + two nodes
            painter.stroke_circle(cx, cy, 21.0 * s, 2.8 * s, accent);
            let arm = [
                PointF::new(cx - 12.0 * s, cy + 8.0 * s),
                PointF::new(cx + 6.0 * s, cy - 6.0 * s),
            ];
            painter.stroke_polyline(&arm, false, 4.5 * s, fg);
            painter.fill_circle(cx + 6.0 * s, cy - 6.0 * s, 7.5 * s, fg);
            painter.fill_circle(
                cx + 6.0 * s,
                cy - 6.0 * s,
                3.2 * s,
                RgbaColor::new(34, 54, 86, 255),
            );
            painter.fill_circle(cx - 11.0 * s, cy + 8.0 * s, 5.2 * s, accent);
        }
        BootTargetKind::Windows => {
            // Crisp 2x2 rounded pane grid
            let pane = 15.0 * s;
            let gap = 4.0 * s;
            let x0 = cx - pane - gap * 0.5;
            let y0 = cy - pane - gap * 0.5;
            let x1 = cx + gap * 0.5;
            let y1 = cy + gap * 0.5;
            let r = 2.5 * s;
            painter.fill_rounded_rect(RectF::new(x0, y0, pane, pane), r, accent);
            painter.fill_rounded_rect(RectF::new(x1, y0, pane, pane), r, fg);
            painter.fill_rounded_rect(RectF::new(x0, y1, pane, pane), r, fg);
            painter.fill_rounded_rect(RectF::new(x1, y1, pane, pane), r, accent);
        }
        BootTargetKind::LinuxUki => {
            // Vector shield + terminal prompt `>_`
            let shield = [
                PointF::new(cx, cy - 21.0 * s),
                PointF::new(cx + 18.0 * s, cy - 13.0 * s),
                PointF::new(cx + 15.0 * s, cy + 8.0 * s),
                PointF::new(cx, cy + 21.0 * s),
                PointF::new(cx - 15.0 * s, cy + 8.0 * s),
                PointF::new(cx - 18.0 * s, cy - 13.0 * s),
            ];
            painter.fill_polygon(&shield, RgbaColor::new(72, 166, 240, 56));
            painter.stroke_polyline(&shield, true, 2.5 * s, accent);

            let prompt = [
                PointF::new(cx - 8.0 * s, cy - 6.0 * s),
                PointF::new(cx - 1.0 * s, cy),
                PointF::new(cx - 8.0 * s, cy + 6.0 * s),
            ];
            painter.stroke_polyline(&prompt, false, 2.6 * s, fg);
            let cursor = [
                PointF::new(cx + 2.0 * s, cy + 6.0 * s),
                PointF::new(cx + 10.0 * s, cy + 6.0 * s),
            ];
            painter.stroke_polyline(&cursor, false, 2.6 * s, fg);
        }
        BootTargetKind::FirmwareSetup => {
            // Octagonal gear badge + center bore
            let gear = [
                PointF::new(cx - 7.0 * s, cy - 19.0 * s),
                PointF::new(cx + 7.0 * s, cy - 19.0 * s),
                PointF::new(cx + 19.0 * s, cy - 7.0 * s),
                PointF::new(cx + 19.0 * s, cy + 7.0 * s),
                PointF::new(cx + 7.0 * s, cy + 19.0 * s),
                PointF::new(cx - 7.0 * s, cy + 19.0 * s),
                PointF::new(cx - 19.0 * s, cy + 7.0 * s),
                PointF::new(cx - 19.0 * s, cy - 7.0 * s),
            ];
            painter.fill_polygon(&gear, RgbaColor::new(92, 168, 232, 48));
            painter.stroke_polyline(&gear, true, 2.5 * s, accent);
            painter.stroke_circle(cx, cy, 8.0 * s, 2.8 * s, fg);
            painter.fill_circle(cx, cy, 2.8 * s, accent);
        }
    }
}

fn paint_card_text_placeholders(
    painter: &mut impl VectorPainter,
    card_rect: RectF,
    target: &BootTargetItem,
    sx: f32,
    sy: f32,
    s: f32,
    selected: bool,
) {
    let text_x = card_rect.x + 132.0 * sx;
    let max_x = card_rect.x + card_rect.width - 208.0 * sx;

    // Title placeholder segments derived from target.label words
    let title_color = if selected {
        RgbaColor::new(242, 248, 255, 255)
    } else {
        RgbaColor::new(198, 210, 228, 240)
    };
    let mut cur_x = text_x;
    for word in target.label.split_whitespace() {
        let seg_w = ((word.len() as f32) * 16.0).clamp(44.0, 176.0) * sx;
        if cur_x + seg_w > max_x {
            break;
        }
        painter.fill_rounded_rect(
            RectF::new(cur_x, card_rect.y + 30.0 * sy, seg_w, 20.0 * sy),
            6.0 * s,
            title_color,
        );
        cur_x += seg_w + 12.0 * sx;
    }

    // Subtitle placeholder segments derived from target.subtitle tokens
    let sub_color = if selected {
        RgbaColor::new(154, 182, 214, 215)
    } else {
        RgbaColor::new(122, 140, 168, 175)
    };
    let mut sub_x = text_x;
    for token in target.subtitle.split_whitespace() {
        if token == "·" {
            if sub_x + 8.0 * sx > max_x {
                break;
            }
            painter.fill_circle(
                sub_x + 3.0 * sx,
                card_rect.y + 72.0 * sy,
                2.5 * s,
                sub_color,
            );
            sub_x += 14.0 * sx;
            continue;
        }
        let seg_w = ((token.len() as f32) * 9.5).clamp(28.0, 138.0) * sx;
        if sub_x + seg_w > max_x {
            break;
        }
        painter.fill_rounded_rect(
            RectF::new(sub_x, card_rect.y + 66.0 * sy, seg_w, 11.0 * sy),
            5.0 * s,
            sub_color,
        );
        sub_x += seg_w + 10.0 * sx;
    }
}

fn paint_footer(painter: &mut impl VectorPainter, scene: &BootMenuScene) {
    let sx = scene.width as f32 / DEFAULT_WIDTH as f32;
    let sy = scene.height as f32 / DEFAULT_HEIGHT as f32;
    let s = sx.min(sy);

    // Subtle divider bar above footer
    painter.fill_rounded_rect(
        RectF::new(96.0 * sx, 706.0 * sy, 1088.0 * sx, 1.5 * sy),
        0.75 * s,
        RgbaColor::new(92, 114, 150, 96),
    );

    // Gamepad / keyboard action hint chips
    let hints: [(f32, f32, RgbaColor); 4] = [
        (96.0, 84.0, RgbaColor::new(108, 196, 255, 255)),
        (264.0, 98.0, RgbaColor::new(110, 214, 154, 255)),
        (446.0, 112.0, RgbaColor::new(244, 196, 104, 255)),
        (642.0, 96.0, RgbaColor::new(178, 154, 246, 255)),
    ];

    for (hx, label_w, accent) in hints {
        let cx = (hx + 14.0) * sx;
        let cy = 742.0 * sy;
        painter.fill_circle(cx, cy, 13.0 * s, RgbaColor::new(30, 42, 64, 235));
        painter.stroke_circle(cx, cy, 13.0 * s, 1.8 * s, accent);
        painter.fill_circle(cx, cy, 4.2 * s, accent);

        painter.fill_rounded_rect(
            RectF::new((hx + 36.0) * sx, 736.0 * sy, label_w * sx, 11.0 * sy),
            5.5 * s,
            RgbaColor::new(154, 174, 204, 190),
        );
    }
}
