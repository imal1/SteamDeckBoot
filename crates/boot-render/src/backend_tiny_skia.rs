use alloc::vec;
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint, Path,
    PathBuilder, PixmapMut, Point, Rect, SpreadMode, Stroke, Transform,
};

use crate::painter::{
    AccentCircle, PointF, RectF, VectorPainter, background_accent_circles,
    paint_background_gradient, paint_card, paint_full_scene,
};
use crate::scene::{BootMenuScene, DirtyRect};
use crate::{FrameSurface, RenderError, RgbaColor};

const KAPPA: f32 = 0.552_284_8;

pub(crate) struct TinySkiaPainter<'a> {
    pixmap: PixmapMut<'a>,
    mask: Option<&'a Mask>,
}

impl<'a> TinySkiaPainter<'a> {
    pub(crate) fn new(pixmap: PixmapMut<'a>, mask: Option<&'a Mask>) -> Self {
        Self { pixmap, mask }
    }
}

fn to_ts_color(c: RgbaColor) -> Color {
    Color::from_rgba8(c.r, c.g, c.b, c.a)
}

fn build_rounded_rect_path(rect: RectF, radius: f32) -> Option<Path> {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    let r = radius.clamp(0.0, (rect.width * 0.5).min(rect.height * 0.5));
    if r <= 0.0 {
        let ts_rect = Rect::from_xywh(rect.x, rect.y, rect.width, rect.height)?;
        return Some(PathBuilder::from_rect(ts_rect));
    }

    let x = rect.x;
    let y = rect.y;
    let w = rect.width;
    let h = rect.height;
    let k = r * KAPPA;

    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn build_polyline_path(points: &[PointF], closed: bool) -> Option<Path> {
    let first = *points.first()?;
    let mut pb = PathBuilder::new();
    pb.move_to(first.x, first.y);
    for pt in &points[1..] {
        pb.line_to(pt.x, pt.y);
    }
    if closed {
        pb.close();
    }
    pb.finish()
}

fn make_linear_gradient_paint(
    start: PointF,
    end: PointF,
    c0: RgbaColor,
    c1: RgbaColor,
) -> Paint<'static> {
    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    if let Some(shader) = LinearGradient::new(
        Point::from_xy(start.x, start.y),
        Point::from_xy(end.x, end.y),
        vec![
            GradientStop::new(0.0, to_ts_color(c0)),
            GradientStop::new(1.0, to_ts_color(c1)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        paint.shader = shader;
    } else {
        paint.set_color(to_ts_color(c0));
    }
    paint
}

fn make_solid_paint(color: RgbaColor) -> Paint<'static> {
    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    paint.set_color(to_ts_color(color));
    paint
}

impl VectorPainter for TinySkiaPainter<'_> {
    fn fill_linear_gradient_rect(
        &mut self,
        rect: RectF,
        start: PointF,
        end: PointF,
        c0: RgbaColor,
        c1: RgbaColor,
    ) {
        let Some(ts_rect) = Rect::from_xywh(rect.x, rect.y, rect.width, rect.height) else {
            return;
        };
        let path = PathBuilder::from_rect(ts_rect);
        let paint = make_linear_gradient_paint(start, end, c0, c1);
        self.pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            self.mask,
        );
    }

    fn fill_linear_gradient_rounded_rect(
        &mut self,
        rect: RectF,
        radius: f32,
        start: PointF,
        end: PointF,
        c0: RgbaColor,
        c1: RgbaColor,
    ) {
        let Some(path) = build_rounded_rect_path(rect, radius) else {
            return;
        };
        let paint = make_linear_gradient_paint(start, end, c0, c1);
        self.pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            self.mask,
        );
    }

    fn fill_rounded_rect(&mut self, rect: RectF, radius: f32, color: RgbaColor) {
        let Some(path) = build_rounded_rect_path(rect, radius) else {
            return;
        };
        let paint = make_solid_paint(color);
        self.pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            self.mask,
        );
    }

    fn stroke_rounded_rect(
        &mut self,
        rect: RectF,
        radius: f32,
        stroke_width: f32,
        color: RgbaColor,
    ) {
        let Some(path) = build_rounded_rect_path(rect, radius) else {
            return;
        };
        let paint = make_solid_paint(color);
        let stroke = Stroke {
            width: stroke_width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), self.mask);
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: RgbaColor) {
        let Some(path) = PathBuilder::from_circle(cx, cy, radius) else {
            return;
        };
        let paint = make_solid_paint(color);
        self.pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            self.mask,
        );
    }

    fn stroke_circle(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        stroke_width: f32,
        color: RgbaColor,
    ) {
        let Some(path) = PathBuilder::from_circle(cx, cy, radius) else {
            return;
        };
        let paint = make_solid_paint(color);
        let stroke = Stroke {
            width: stroke_width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), self.mask);
    }

    fn fill_polygon(&mut self, points: &[PointF], color: RgbaColor) {
        let Some(path) = build_polyline_path(points, true) else {
            return;
        };
        let paint = make_solid_paint(color);
        self.pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            self.mask,
        );
    }

    fn stroke_polyline(
        &mut self,
        points: &[PointF],
        closed: bool,
        stroke_width: f32,
        color: RgbaColor,
    ) {
        let Some(path) = build_polyline_path(points, closed) else {
            return;
        };
        let paint = make_solid_paint(color);
        let stroke = Stroke {
            width: stroke_width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), self.mask);
    }
}

pub(crate) fn render_full(
    scene: &BootMenuScene,
    surface: &mut FrameSurface,
) -> Result<(), RenderError> {
    let w = surface.width();
    let h = surface.height();
    let pixmap = PixmapMut::from_bytes(surface.pixels_mut(), w, h)
        .ok_or(RenderError::BackendAllocationFailed)?;
    let mut painter = TinySkiaPainter::new(pixmap, None);
    paint_full_scene(&mut painter, scene);
    Ok(())
}

fn circle_intersects_dirty(circle: AccentCircle, dirty: DirtyRect) -> bool {
    let dx0 = dirty.x as f32;
    let dy0 = dirty.y as f32;
    let dx1 = (dirty.x + dirty.width) as f32;
    let dy1 = (dirty.y + dirty.height) as f32;
    let r = circle.radius + 1.0;
    circle.cx + r >= dx0 && circle.cx - r <= dx1 && circle.cy + r >= dy0 && circle.cy - r <= dy1
}

pub(crate) fn render_cards_dirty_rects(
    scene: &BootMenuScene,
    updates: &[(usize, DirtyRect)],
    surface: &mut FrameSurface,
) -> Result<(), RenderError> {
    if updates.is_empty() {
        return Ok(());
    }

    let w = surface.width();
    let h = surface.height();

    // 1. Repaint exact background linear gradient strictly within each dirty rect (no mask).
    {
        let pixmap = PixmapMut::from_bytes(surface.pixels_mut(), w, h)
            .ok_or(RenderError::BackendAllocationFailed)?;
        let mut painter = TinySkiaPainter::new(pixmap, None);
        for &(_, dirty) in updates {
            let dirty_bounds = RectF::new(
                dirty.x as f32,
                dirty.y as f32,
                dirty.width as f32,
                dirty.height as f32,
            );
            paint_background_gradient(&mut painter, scene, dirty_bounds);
        }
    }

    // 2. Repaint only intersecting decorative background circles through a single shared clip mask.
    let circles = background_accent_circles(scene);
    let any_circle_hit = circles
        .iter()
        .any(|c| updates.iter().any(|&(_, d)| circle_intersects_dirty(*c, d)));
    if any_circle_hit {
        let mut clip_mask = Mask::new(w, h).ok_or(RenderError::BackendAllocationFailed)?;
        let stride = w as usize;
        let mask_bytes = clip_mask.data_mut();
        for &(_, dirty) in updates {
            let x0 = dirty.x as usize;
            let x1 = (dirty.x + dirty.width) as usize;
            for row in (dirty.y as usize)..((dirty.y + dirty.height) as usize) {
                mask_bytes[row * stride + x0..row * stride + x1].fill(0xFF);
            }
        }

        let pixmap = PixmapMut::from_bytes(surface.pixels_mut(), w, h)
            .ok_or(RenderError::BackendAllocationFailed)?;
        let mut painter = TinySkiaPainter::new(pixmap, Some(&clip_mask));
        for circle in circles {
            if updates
                .iter()
                .any(|&(_, d)| circle_intersects_dirty(circle, d))
            {
                painter.fill_circle(circle.cx, circle.cy, circle.radius, circle.color);
            }
        }
    }

    // 3. Repaint the affected Boot Target cards directly in identity coordinates (no mask).
    {
        let pixmap = PixmapMut::from_bytes(surface.pixels_mut(), w, h)
            .ok_or(RenderError::BackendAllocationFailed)?;
        let mut painter = TinySkiaPainter::new(pixmap, None);
        for &(card_index, _) in updates {
            paint_card(&mut painter, scene, card_index);
        }
    }

    Ok(())
}
