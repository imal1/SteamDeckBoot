use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::kurbo::{BezPath, Cap, Circle, Join, Point, Rect, RoundedRect, Shape, Stroke};
use vello_cpu::peniko::{ColorStop, ColorStops, Extend, Gradient, LinearGradientPosition};
use vello_cpu::{
    Pixmap, PixmapMut, RasterizerSettings, RenderContext, RenderMode, RenderSettings, Resources,
    TargetInit,
};

use crate::painter::{
    PointF, RectF, VectorPainter, paint_background, paint_card, paint_full_scene,
};
use crate::scene::{BootMenuScene, DirtyRect};
use crate::{FrameSurface, RenderError, RgbaColor};

const PATH_TOLERANCE: f64 = 0.1;

struct VelloCpuPainter<'a> {
    ctx: &'a mut RenderContext,
}

impl<'a> VelloCpuPainter<'a> {
    fn new(ctx: &'a mut RenderContext) -> Self {
        Self { ctx }
    }
}

fn to_vello_color(c: RgbaColor) -> AlphaColor<Srgb> {
    AlphaColor::<Srgb>::from_rgba8(c.r, c.g, c.b, c.a)
}

fn to_kurbo_rect(rect: RectF) -> Rect {
    Rect::new(
        f64::from(rect.x),
        f64::from(rect.y),
        f64::from(rect.x + rect.width),
        f64::from(rect.y + rect.height),
    )
}

fn build_rounded_rect_path(rect: RectF, radius: f32) -> BezPath {
    let r = f64::from(radius.clamp(0.0, (rect.width * 0.5).min(rect.height * 0.5)));
    let rr = RoundedRect::from_rect(to_kurbo_rect(rect), r);
    rr.to_path(PATH_TOLERANCE)
}

fn build_polyline_path(points: &[PointF], closed: bool) -> Option<BezPath> {
    let first = *points.first()?;
    let mut path = BezPath::new();
    path.move_to(Point::new(f64::from(first.x), f64::from(first.y)));
    for pt in &points[1..] {
        path.line_to(Point::new(f64::from(pt.x), f64::from(pt.y)));
    }
    if closed {
        path.close_path();
    }
    Some(path)
}

fn make_linear_gradient(start: PointF, end: PointF, c0: RgbaColor, c1: RgbaColor) -> Gradient {
    Gradient {
        kind: LinearGradientPosition {
            start: Point::new(f64::from(start.x), f64::from(start.y)),
            end: Point::new(f64::from(end.x), f64::from(end.y)),
        }
        .into(),
        stops: ColorStops::from(
            [
                ColorStop::from((0.0_f32, to_vello_color(c0))),
                ColorStop::from((1.0_f32, to_vello_color(c1))),
            ]
            .as_slice(),
        ),
        extend: Extend::Pad,
        ..Default::default()
    }
}

fn make_round_stroke(width: f32) -> Stroke {
    Stroke::new(f64::from(width))
        .with_caps(Cap::Round)
        .with_join(Join::Round)
}

fn render_settings() -> RenderSettings {
    RenderSettings {
        num_threads: 0,
        ..RenderSettings::default()
    }
}

impl VectorPainter for VelloCpuPainter<'_> {
    fn fill_linear_gradient_rect(
        &mut self,
        rect: RectF,
        start: PointF,
        end: PointF,
        c0: RgbaColor,
        c1: RgbaColor,
    ) {
        self.ctx.set_paint(make_linear_gradient(start, end, c0, c1));
        self.ctx.fill_rect(&to_kurbo_rect(rect));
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
        let path = build_rounded_rect_path(rect, radius);
        self.ctx.set_paint(make_linear_gradient(start, end, c0, c1));
        self.ctx.fill_path(&path);
    }

    fn fill_rounded_rect(&mut self, rect: RectF, radius: f32, color: RgbaColor) {
        let path = build_rounded_rect_path(rect, radius);
        self.ctx.set_paint(to_vello_color(color));
        self.ctx.fill_path(&path);
    }

    fn stroke_rounded_rect(
        &mut self,
        rect: RectF,
        radius: f32,
        stroke_width: f32,
        color: RgbaColor,
    ) {
        let path = build_rounded_rect_path(rect, radius);
        self.ctx.set_paint(to_vello_color(color));
        self.ctx.set_stroke(make_round_stroke(stroke_width));
        self.ctx.stroke_path(&path);
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: RgbaColor) {
        let path =
            Circle::new((f64::from(cx), f64::from(cy)), f64::from(radius)).to_path(PATH_TOLERANCE);
        self.ctx.set_paint(to_vello_color(color));
        self.ctx.fill_path(&path);
    }

    fn stroke_circle(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        stroke_width: f32,
        color: RgbaColor,
    ) {
        let path =
            Circle::new((f64::from(cx), f64::from(cy)), f64::from(radius)).to_path(PATH_TOLERANCE);
        self.ctx.set_paint(to_vello_color(color));
        self.ctx.set_stroke(make_round_stroke(stroke_width));
        self.ctx.stroke_path(&path);
    }

    fn fill_polygon(&mut self, points: &[PointF], color: RgbaColor) {
        let Some(path) = build_polyline_path(points, true) else {
            return;
        };
        self.ctx.set_paint(to_vello_color(color));
        self.ctx.fill_path(&path);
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
        self.ctx.set_paint(to_vello_color(color));
        self.ctx.set_stroke(make_round_stroke(stroke_width));
        self.ctx.stroke_path(&path);
    }
}

pub(crate) fn render_full(
    scene: &BootMenuScene,
    surface: &mut FrameSurface,
) -> Result<(), RenderError> {
    let w = u16::try_from(surface.width()).map_err(|_| RenderError::BackendAllocationFailed)?;
    let h = u16::try_from(surface.height()).map_err(|_| RenderError::BackendAllocationFailed)?;

    let mut ctx = RenderContext::new_with(w, h, render_settings());
    {
        let mut painter = VelloCpuPainter::new(&mut ctx);
        paint_full_scene(&mut painter, scene);
    }
    ctx.flush();

    let mut resources = Resources::new();
    let target =
        PixmapMut::new(w, h, surface.pixels_mut()).ok_or(RenderError::BackendAllocationFailed)?;
    ctx.render_with(
        target,
        &mut resources,
        RasterizerSettings {
            render_mode: RenderMode::OptimizeSpeed,
            target_init: TargetInit::Clear(AlphaColor::TRANSPARENT),
            offset: (0, 0),
            ..RasterizerSettings::default()
        },
    );
    Ok(())
}

pub(crate) fn render_card_dirty_rect(
    scene: &BootMenuScene,
    card_index: usize,
    dirty: DirtyRect,
    surface: &mut FrameSurface,
) -> Result<(), RenderError> {
    let w = u16::try_from(surface.width()).map_err(|_| RenderError::BackendAllocationFailed)?;
    let h = u16::try_from(surface.height()).map_err(|_| RenderError::BackendAllocationFailed)?;
    let tw = u16::try_from(dirty.width).map_err(|_| RenderError::BackendAllocationFailed)?;
    let th = u16::try_from(dirty.height).map_err(|_| RenderError::BackendAllocationFailed)?;

    let mut ctx = RenderContext::new_with(w, h, render_settings());
    {
        let mut painter = VelloCpuPainter::new(&mut ctx);
        paint_background(&mut painter, scene);
        paint_card(&mut painter, scene, card_index);
    }
    ctx.flush();

    let mut resources = Resources::new();
    let mut tile = Pixmap::new(tw, th);
    ctx.render_with(
        &mut tile,
        &mut resources,
        RasterizerSettings {
            render_mode: RenderMode::OptimizeSpeed,
            target_init: TargetInit::Clear(AlphaColor::TRANSPARENT),
            offset: (-(dirty.x as i32), -(dirty.y as i32)),
            ..RasterizerSettings::default()
        },
    );

    blit_tile_into_surface(tile.data_as_u8_slice(), dirty, surface);
    Ok(())
}

fn blit_tile_into_surface(tile_rgba: &[u8], dirty: DirtyRect, surface: &mut FrameSurface) {
    let dst_stride = (surface.width() as usize) * 4;
    let src_stride = (dirty.width as usize) * 4;
    let dst = surface.pixels_mut();
    for row in 0..(dirty.height as usize) {
        let src_start = row * src_stride;
        let dst_start = ((dirty.y as usize) + row) * dst_stride + (dirty.x as usize) * 4;
        dst[dst_start..dst_start + src_stride]
            .copy_from_slice(&tile_rgba[src_start..src_start + src_stride]);
    }
}
