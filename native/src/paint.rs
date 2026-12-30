//! Paint the scene with Skia, composite cached layers for animated subtrees, and hit test.

use std::collections::HashMap;

use skia_safe::{
    paint::Style as PaintStyle, rrect::Corner, BlurStyle, Canvas, ClipOp, Color, FilterMode, Image,
    ImageInfo, MaskFilter, Matrix, MipmapMode, Paint, Path, Point, RRect, Rect, SamplingOptions,
    TileMode, Vector,
};

use crate::lottie::Lotties;
use crate::scene::{Kind, Node, PointerEvents, ResizeMode, Scene, TOp, Tag};
use crate::schema::*;
use crate::svg::Svgs;
use crate::yoga::{self, edge};

/// A subtree rendered to a texture while its transform or opacity animates (§7).
pub struct LayerCache {
    pub image: Image,
    pub bounds: Rect,
    pub content_gen: u64,
    pub scale: f32,
}

pub struct PaintCtx<'a> {
    pub images: &'a HashMap<Tag, Image>,
    /// Newest frame of each Video node (empty without the `video` feature).
    pub videos: &'a HashMap<Tag, Image>,
    /// Newest frame of each GLView node (webgl.rs).
    pub gl_views: &'a HashMap<Tag, Image>,
    /// Newest frame of each WPE web view (web_frames.rs; empty without the `wpe` feature).
    pub webs: &'a HashMap<Tag, Image>,
    pub lotties: &'a Lotties,
    pub svgs: &'a Svgs,
    #[cfg(feature = "rive")]
    pub rives: &'a crate::rive::Rives,
    pub layers: &'a mut HashMap<Tag, LayerCache>,
    /// Increments whenever anything other than animation values changes.
    pub content_gen: u64,
    pub scale: f32,
    pub layer_hits: u32,
    pub layer_misses: u32,
    pub input: crate::text_input::InputPaint,
}

/// RN transforms apply around the center of the view.
pub fn transform_matrix(ops: &[TOp], w: f32, h: f32) -> Matrix {
    let mut m = Matrix::new_identity();
    if ops.is_empty() {
        return m;
    }
    m.pre_translate((w / 2.0, h / 2.0));
    for op in ops {
        match op.kind {
            TK_TRANSLATE_X => {
                m.pre_translate((op.value, 0.0));
            }
            TK_TRANSLATE_Y => {
                m.pre_translate((0.0, op.value));
            }
            TK_SCALE => {
                m.pre_scale((op.value, op.value), None);
            }
            TK_SCALE_X => {
                m.pre_scale((op.value, 1.0), None);
            }
            TK_SCALE_Y => {
                m.pre_scale((1.0, op.value), None);
            }
            TK_ROTATE | TK_ROTATE_Z => {
                m.pre_rotate(op.value, None);
            }
            // No perspective yet: project the 3D rotation onto the plane.
            TK_ROTATE_X => {
                m.pre_scale((1.0, op.value.to_radians().cos()), None);
            }
            TK_ROTATE_Y => {
                m.pre_scale((op.value.to_radians().cos(), 1.0), None);
            }
            _ => {}
        }
    }
    m.pre_translate((-w / 2.0, -h / 2.0));
    m
}

fn local_matrix(node: &Node) -> Matrix {
    let [x, y, w, h] = node.layout;
    let mut m = Matrix::translate((x, y));
    m.pre_concat(&transform_matrix(node.effective_transform(), w, h));
    m
}

fn rrect(node: &Node, rect: Rect) -> RRect {
    let r = node.style.radii();
    let radii = r.map(|v| Vector::new(v, v));
    RRect::new_rect_radii(rect, &radii)
}

/// The padding edge of a border box, as CSS computes it: each corner radius minus the border
/// width of the two sides that meet there, never below zero. `rr` is the outer box (Skia has
/// already scaled radii that do not fit); `b` is (left, top, right, bottom).
fn inner_rrect(rr: &RRect, b: [f32; 4]) -> RRect {
    let o = rr.rect();
    let inner = Rect::new(o.left + b[0], o.top + b[1], o.right - b[2], o.bottom - b[3]);
    let shrink = |c: Corner, bx: f32, by: f32| {
        let r = rr.radii(c);
        Vector::new((r.x - bx).max(0.0), (r.y - by).max(0.0))
    };
    let radii = [
        shrink(Corner::UpperLeft, b[0], b[1]),
        shrink(Corner::UpperRight, b[2], b[1]),
        shrink(Corner::LowerRight, b[2], b[3]),
        shrink(Corner::LowerLeft, b[0], b[3]),
    ];
    RRect::new_rect_radii(inner, &radii)
}

/// Draw the border ring. One colour: the ring itself. Several: each side is a trapezoid from
/// the outer edge to the inner edge, joined on the corner diagonals as Chromium does, clipped
/// to the ring.
fn draw_border(canvas: &Canvas, rr: &RRect, b: [f32; 4], colors: [Color; 4]) {
    let inner = inner_rrect(rr, b);
    let mut p = Paint::default();
    p.set_anti_alias(true);
    if colors.iter().all(|c| *c == colors[0]) {
        p.set_color(colors[0]);
        canvas.draw_drrect(rr, inner, &p);
        return;
    }
    let o = rr.rect();
    let i = inner.rect();
    let (tl, tr, br, bl) = (
        Point::new(o.left, o.top),
        Point::new(o.right, o.top),
        Point::new(o.right, o.bottom),
        Point::new(o.left, o.bottom),
    );
    let (itl, itr, ibr, ibl) = (
        Point::new(i.left, i.top),
        Point::new(i.right, i.top),
        Point::new(i.right, i.bottom),
        Point::new(i.left, i.bottom),
    );
    // (top, right, bottom, left), with the width of each side for the skip test.
    let sides = [
        ([tl, tr, itr, itl], b[1]),
        ([tr, br, ibr, itr], b[2]),
        ([br, bl, ibl, ibr], b[3]),
        ([bl, tl, itl, ibl], b[0]),
    ];
    canvas.save();
    canvas.clip_rrect(rr, ClipOp::Intersect, true);
    canvas.clip_rrect(inner, ClipOp::Difference, true);
    for ((quad, width), color) in sides.into_iter().zip(colors) {
        if width <= 0.0 || color.a() == 0 {
            continue;
        }
        p.set_color(color);
        canvas.draw_path(&Path::polygon(&quad, true, None, None), &p);
    }
    canvas.restore();
}

/// Draw the box shadow outside the border box (CSS box-shadow, as react-native-web maps RN
/// shadow props).
fn draw_shadow(canvas: &Canvas, rr: &RRect, node: &Node) {
    let shadow = node.style.shadow;
    let Some(color) = shadow.paint_color() else {
        return;
    };
    let mut p = Paint::default();
    p.set_anti_alias(true);
    p.set_color(color);
    if shadow.radius > 0.0 {
        p.set_mask_filter(MaskFilter::blur(
            BlurStyle::Normal,
            shadow.radius / 2.0,
            false,
        ));
    }
    canvas.save();
    canvas.clip_rrect(rr, ClipOp::Difference, true);
    canvas.draw_rrect(
        rr.with_offset(Vector::new(shadow.offset[0], shadow.offset[1])),
        &p,
    );
    canvas.restore();
}

/// Where the node's own shadow can draw, in its local space.
fn shadow_bounds(node: &Node, rect: Rect) -> Option<Rect> {
    let shadow = node.style.shadow;
    shadow.paint_color()?;
    // A Gaussian with sigma radius / 2 is invisible beyond 3 sigma.
    let out = shadow.radius * 1.5;
    Some(
        rect.with_offset(Vector::new(shadow.offset[0], shadow.offset[1]))
            .with_outset((out, out)),
    )
}

fn borders(node: &Node) -> [f32; 4] {
    if node.yg.is_null() {
        return [0.0; 4];
    }
    unsafe {
        [
            yoga::YGNodeLayoutGetBorder(node.yg, edge::LEFT),
            yoga::YGNodeLayoutGetBorder(node.yg, edge::TOP),
            yoga::YGNodeLayoutGetBorder(node.yg, edge::RIGHT),
            yoga::YGNodeLayoutGetBorder(node.yg, edge::BOTTOM),
        ]
    }
}

fn padding(node: &Node) -> [f32; 2] {
    unsafe {
        [
            yoga::YGNodeLayoutGetPadding(node.yg, edge::LEFT),
            yoga::YGNodeLayoutGetPadding(node.yg, edge::TOP),
        ]
    }
}

pub fn paint_scene(scene: &mut Scene, canvas: &Canvas, ctx: &mut PaintCtx) {
    canvas.clear(Color::BLACK);
    canvas.save();
    canvas.scale((ctx.scale, ctx.scale));
    paint_node(
        scene,
        crate::scene::ROOT,
        canvas,
        &Matrix::new_identity(),
        ctx,
        false,
    );
    canvas.restore();
}

/// One node and its children alone, in the node's own space (no transform or opacity of its
/// own), for a picture of it (`render::node_shot`). Call after the frame is painted: it uses
/// that frame's world matrices, so hit testing stays as the frame left it.
pub fn paint_alone(scene: &mut Scene, tag: Tag, canvas: &Canvas, ctx: &mut PaintCtx) {
    let Some(node) = scene.nodes.get(&tag) else {
        return;
    };
    if node.style.display_none {
        return;
    }
    let world = node.world;
    // As drawing into a layer: nested layers are drawn here, not from their cache.
    paint_content(scene, tag, canvas, &world, ctx, true);
}

/// `in_layer`: we are drawing into a layer texture, so nested layers are drawn directly.
fn paint_node(
    scene: &mut Scene,
    tag: Tag,
    canvas: &Canvas,
    parent_world: &Matrix,
    ctx: &mut PaintCtx,
    in_layer: bool,
) {
    let Some(node) = scene.nodes.get_mut(&tag) else {
        return;
    };
    if node.style.display_none || node.kind == Kind::RawText {
        return;
    }
    let local = local_matrix(node);
    let world = Matrix::concat(parent_world, &local);
    node.world = world;
    let opacity = node.effective_opacity();
    if opacity <= 0.0 {
        // Still record world matrices of the subtree for hit testing.
        let child_world = children_world(&scene.nodes[&tag], &world);
        for c in drawn_children(scene, tag) {
            update_world(scene, c, &child_world);
        }
        return;
    }
    let use_layer = node.layer && !in_layer;
    canvas.save();
    canvas.concat(&local);
    if use_layer {
        composite_layer(scene, tag, canvas, &world, opacity, ctx);
    } else {
        if opacity < 1.0 {
            let [_, _, w, h] = scene.nodes[&tag].layout;
            canvas.save_layer_alpha_f(
                Rect::from_wh(w, h).with_outset((w.max(h), w.max(h))),
                opacity,
            );
        }
        paint_content(scene, tag, canvas, &world, ctx, in_layer);
        if opacity < 1.0 {
            canvas.restore();
        }
    }
    canvas.restore();
}

fn update_world(scene: &mut Scene, tag: Tag, parent_world: &Matrix) {
    let Some(node) = scene.nodes.get_mut(&tag) else {
        return;
    };
    let world = Matrix::concat(parent_world, &local_matrix(node));
    node.world = world;
    let child_world = children_world(node, &world);
    for c in drawn_children(scene, tag) {
        update_world(scene, c, &child_world);
    }
}

/// The world matrix that the children of a node are placed in: a ScrollView's children are
/// moved by its scroll offset.
fn children_world(node: &Node, world: &Matrix) -> Matrix {
    let [sx, sy] = node.scroll_offset;
    if sx == 0.0 && sy == 0.0 {
        *world
    } else {
        Matrix::concat(world, &Matrix::translate((-sx, -sy)))
    }
}

/// The children that a node draws, in paint order. A Text draws its paragraph (its spans) and
/// then its inline views, which have their place in its space.
fn drawn_children(scene: &Scene, tag: Tag) -> Vec<Tag> {
    if scene.nodes[&tag].kind == Kind::Text {
        crate::text::inline_views(scene, tag)
    } else {
        scene.paint_order(tag)
    }
}

/// Paint the node itself (in its local space, without its transform) and its children.
fn paint_content(
    scene: &mut Scene,
    tag: Tag,
    canvas: &Canvas,
    world: &Matrix,
    ctx: &mut PaintCtx,
    in_layer: bool,
) {
    let node = &scene.nodes[&tag];
    let [_, _, w, h] = node.layout;
    let rect = Rect::from_wh(w, h);
    let rr = rrect(node, rect);
    draw_shadow(canvas, &rr, node);
    if let Some(b) = &node.style.backdrop {
        draw_backdrop(canvas, rect, rr, b);
    }
    if let Some(bg) = node.style.background {
        let mut p = Paint::default();
        p.set_anti_alias(true);
        p.set_color(bg);
        canvas.draw_rrect(rr, &p);
    }
    if let Some(g) = &node.style.gradient {
        let point = |(x, y): (f32, f32)| Point::new(x * w, y * h);
        let shader = skia_safe::shader::Shader::linear_gradient(
            (point(g.start), point(g.end)),
            g.colors.as_slice(),
            g.locations.as_deref(),
            skia_safe::TileMode::Clamp,
            None,
            None,
        );
        let mut p = Paint::default();
        p.set_anti_alias(true);
        p.set_shader(shader);
        canvas.draw_rrect(rr, &p);
    }
    match node.kind {
        Kind::Text => {
            if let Some(par) = node.text_ctx.as_ref().and_then(|c| c.paragraph.as_ref()) {
                let b = borders(node);
                let pd = padding(node);
                par.paint(canvas, Point::new(b[0] + pd[0], b[1] + pd[1]));
            }
        }
        Kind::Image => {
            if let Some(img) = ctx.images.get(&tag) {
                draw_image(
                    canvas,
                    img,
                    rect,
                    rr,
                    node.style.resize_mode,
                    node.style.tint,
                    &node.style.image_filter,
                );
            }
        }
        Kind::Video => match ctx.videos.get(&tag) {
            Some(img) => draw_video(canvas, img, rect, rr, &node.style),
            None => draw_video_placeholder(canvas, rect),
        },
        Kind::Lottie => {
            if let Some(player) = ctx.lotties.get(&tag) {
                player.paint(canvas, rect);
            }
        }
        Kind::Svg => ctx.svgs.paint(tag, canvas, rect),
        Kind::WebView => {
            if let Some(img) = ctx.webs.get(&tag) {
                // The page renders at the view's size in device px: draw it 1:1 into the box.
                canvas.save();
                canvas.clip_rrect(rr, ClipOp::Intersect, true);
                let sampling = SamplingOptions::new(FilterMode::Linear, MipmapMode::None);
                canvas.draw_image_rect_with_sampling_options(
                    img,
                    None,
                    Rect::from_wh(
                        img.width() as f32 / ctx.scale,
                        img.height() as f32 / ctx.scale,
                    ),
                    sampling,
                    &Paint::default(),
                );
                canvas.restore();
            }
        }
        Kind::GlView => {
            if let Some(img) = ctx.gl_views.get(&tag) {
                let paint = Paint::default();
                canvas.draw_image_rect_with_sampling_options(
                    img,
                    None,
                    rect,
                    SamplingOptions::new(FilterMode::Linear, MipmapMode::None),
                    &paint,
                );
            }
        }
        #[cfg(feature = "rive")]
        Kind::Rive => {
            if let Some(player) = ctx.rives.get(&tag) {
                player.paint(canvas, rect);
            }
        }
        _ => {}
    }
    let b = borders(node);
    if b.iter().any(|v| *v > 0.0) {
        draw_border(canvas, &rr, b, node.style.border_colors());
    }
    let clip = node.style.overflow_hidden;
    if clip {
        canvas.save();
        canvas.clip_rrect(rr, ClipOp::Intersect, true);
    }
    // A ScrollView draws its children moved by its scroll offset.
    let [sx, sy] = node.scroll_offset;
    let scrolled = sx != 0.0 || sy != 0.0;
    let child_world = children_world(node, world);
    if scrolled {
        canvas.save();
        canvas.translate((-sx, -sy));
    }
    let is_input = scene.nodes[&tag].kind == Kind::TextInput;
    if is_input {
        crate::text_input::paint_selection(scene, tag, canvas, ctx.input);
    }
    for c in drawn_children(scene, tag) {
        paint_node(scene, c, canvas, &child_world, ctx, in_layer);
    }
    if is_input {
        crate::text_input::paint_caret(scene, tag, canvas, ctx.input);
    }
    if scrolled {
        canvas.restore();
    }
    if clip {
        canvas.restore();
    }
}

/// Bounds of a subtree in the node's local space (layout rects only, without child transforms).
fn subtree_bounds(scene: &Scene, tag: Tag) -> Rect {
    let node = &scene.nodes[&tag];
    let mut r = Rect::from_wh(node.layout[2], node.layout[3]);
    if let Some(s) = shadow_bounds(node, r) {
        r.join(s);
    }
    if !node.style.overflow_hidden {
        for c in &node.children {
            if let Some(cn) = scene.nodes.get(c) {
                if cn.kind == Kind::RawText {
                    continue;
                }
                let mut cb = subtree_bounds(scene, *c);
                cb.offset((cn.layout[0], cn.layout[1]));
                r.join(cb);
            }
        }
    }
    r
}

fn composite_layer(
    scene: &mut Scene,
    tag: Tag,
    canvas: &Canvas,
    world: &Matrix,
    opacity: f32,
    ctx: &mut PaintCtx,
) {
    let fresh = ctx
        .layers
        .get(&tag)
        .is_some_and(|l| l.content_gen == ctx.content_gen && l.scale == ctx.scale);
    if fresh {
        ctx.layer_hits += 1;
        // Children were not painted, so update their world matrices for hit testing.
        let child_world = children_world(&scene.nodes[&tag], world);
        for c in drawn_children(scene, tag) {
            update_world(scene, c, &child_world);
        }
    } else {
        ctx.layer_misses += 1;
        let b = subtree_bounds(scene, tag);
        let bounds = Rect::new(
            b.left.floor(),
            b.top.floor(),
            b.right.ceil(),
            b.bottom.ceil(),
        );
        let size = (
            (bounds.width() * ctx.scale).ceil() as i32,
            (bounds.height() * ctx.scale).ceil() as i32,
        );
        if size.0 <= 0 || size.1 <= 0 {
            return;
        }
        let Some(mut surface) = canvas
            .new_surface(&ImageInfo::new_n32_premul(size, None), None)
            .or_else(|| skia_safe::surfaces::raster_n32_premul(size))
        else {
            return;
        };
        {
            let lc = surface.canvas();
            lc.clear(Color::TRANSPARENT);
            lc.scale((ctx.scale, ctx.scale));
            lc.translate((-bounds.left, -bounds.top));
            paint_content(scene, tag, lc, world, ctx, true);
        }
        let image = surface.image_snapshot();
        ctx.layers.insert(
            tag,
            LayerCache {
                image,
                bounds,
                content_gen: ctx.content_gen,
                scale: ctx.scale,
            },
        );
    }
    let layer = &ctx.layers[&tag];
    let mut p = Paint::default();
    p.set_alpha_f(opacity);
    let sampling = SamplingOptions::new(FilterMode::Linear, MipmapMode::None);
    canvas.draw_image_rect_with_sampling_options(&layer.image, None, layer.bounds, sampling, &p);
}

/// A video frame, in the node's own display aspect ratio when it has one.
fn draw_video(canvas: &Canvas, img: &Image, rect: Rect, rr: RRect, style: &crate::scene::Style) {
    let Some(aspect) = style.video_aspect else {
        return draw_image(
            canvas,
            img,
            rect,
            rr,
            style.resize_mode,
            None,
            &Default::default(),
        );
    };
    let ih = img.height() as f32;
    if ih <= 0.0 || rect.is_empty() {
        return;
    }
    canvas.save();
    canvas.clip_rrect(rr, ClipOp::Intersect, true);
    let mut p = Paint::default();
    p.set_anti_alias(true);
    let sampling = SamplingOptions::new(FilterMode::Linear, MipmapMode::Linear);
    let mode = match style.resize_mode {
        ResizeMode::Repeat => ResizeMode::Stretch,
        m => m,
    };
    let dst = fit_rect(mode, ih * aspect, ih, rect);
    canvas.draw_image_rect_with_sampling_options(img, None, dst, sampling, &p);
    canvas.restore();
}

/// BlurView: blur what is already painted under the node's box, tint it, and mask both
/// (progressive blur). In an opacity layer, only what that layer holds is behind.
fn draw_backdrop(canvas: &Canvas, rect: Rect, rr: RRect, b: &crate::scene::Backdrop) {
    let tint = |canvas: &Canvas| {
        if let Some(t) = b.tint {
            let mut p = Paint::default();
            p.set_color(t);
            canvas.draw_rect(rect, &p);
        }
    };
    canvas.save();
    canvas.clip_rrect(rr, ClipOp::Intersect, true);
    // Cropped to the box: its edge pixels repeat, so what is around it does not bleed in.
    let blur = (b.sigma > 0.0)
        .then(|| skia_safe::image_filters::blur((b.sigma, b.sigma), TileMode::Clamp, None, rect))
        .flatten();
    if let Some(blur) = blur {
        let rec = skia_safe::canvas::SaveLayerRec::default()
            .bounds(&rect)
            .backdrop(&blur);
        canvas.save_layer(&rec);
        tint(canvas);
        if let Some(m) = &b.mask {
            let (w, h) = (rect.width(), rect.height());
            let point = |(x, y): (f32, f32)| Point::new(x * w, y * h);
            let mut p = Paint::default();
            p.set_shader(skia_safe::shader::Shader::linear_gradient(
                (point(m.start), point(m.end)),
                m.colors.as_slice(),
                m.locations.as_deref(),
                TileMode::Clamp,
                None,
                None,
            ));
            p.set_blend_mode(skia_safe::BlendMode::DstIn);
            canvas.draw_rect(rect, &p);
        }
        canvas.restore();
    } else {
        tint(canvas);
    }
    canvas.restore();
}

fn draw_image(
    canvas: &Canvas,
    img: &Image,
    rect: Rect,
    rr: RRect,
    mode: ResizeMode,
    tint: Option<Color>,
    filter: &crate::scene::ImageFilterSpec,
) {
    let (iw, ih) = (img.width() as f32, img.height() as f32);
    if iw <= 0.0 || ih <= 0.0 || rect.is_empty() {
        return;
    }
    canvas.save();
    canvas.clip_rrect(rr, ClipOp::Intersect, true);
    let mut p = Paint::default();
    p.set_anti_alias(true);
    let tint = tint.and_then(|t| skia_safe::color_filters::blend(t, skia_safe::BlendMode::SrcIn));
    let matrix = filter
        .matrix
        .map(|m| skia_safe::color_filters::matrix_row_major(&m, None));
    // The tint first, then the image's color matrix.
    p.set_color_filter(match (tint, matrix) {
        (Some(t), Some(m)) => Some(m.composed(t).unwrap_or(m)),
        (t, m) => m.or(t),
    });
    let sampling = SamplingOptions::new(FilterMode::Linear, MipmapMode::Linear);
    // The blur reads the picture only (cropped to where it is drawn), so the clamp mode
    // repeats its edge pixels rather than fading into what is around it.
    let blur = |p: &mut Paint, crop: Rect| {
        let sigma = filter.sigma();
        if sigma > 0.0 {
            p.set_image_filter(skia_safe::image_filters::blur(
                (sigma, sigma),
                filter.blur_tile.unwrap_or(TileMode::Clamp),
                None,
                crop,
            ));
        }
    };
    match mode {
        ResizeMode::Repeat => {
            if let Some(shader) =
                img.to_shader((TileMode::Repeat, TileMode::Repeat), sampling, None)
            {
                p.set_shader(shader);
                blur(&mut p, rect);
                canvas.draw_rect(rect, &p);
            }
        }
        _ => {
            let dst = fit_rect(mode, iw, ih, rect);
            blur(&mut p, dst);
            canvas.draw_image_rect_with_sampling_options(img, None, dst, sampling, &p);
        }
    }
    canvas.restore();
}

pub fn fit_rect(mode: ResizeMode, iw: f32, ih: f32, rect: Rect) -> Rect {
    let (w, h) = (rect.width(), rect.height());
    let (dw, dh) = match mode {
        ResizeMode::Stretch | ResizeMode::Repeat => (w, h),
        ResizeMode::Cover => {
            let s = (w / iw).max(h / ih);
            (iw * s, ih * s)
        }
        ResizeMode::Contain => {
            let s = (w / iw).min(h / ih);
            (iw * s, ih * s)
        }
        ResizeMode::Center => {
            let s = (w / iw).min(h / ih).min(1.0);
            (iw * s, ih * s)
        }
    };
    Rect::from_xywh(
        rect.left + (w - dw) / 2.0,
        rect.top + (h - dh) / 2.0,
        dw,
        dh,
    )
}

fn draw_video_placeholder(canvas: &Canvas, rect: Rect) {
    let mut p = Paint::default();
    p.set_color(Color::from_rgb(20, 20, 20));
    canvas.draw_rect(rect, &p);
    p.set_color(Color::from_rgb(90, 90, 90));
    p.set_style(PaintStyle::Fill);
    p.set_anti_alias(true);
    let c = rect.center();
    let s = rect.width().min(rect.height()) * 0.15;
    let mut path = skia_safe::PathBuilder::new();
    path.move_to((c.x - s * 0.6, c.y - s));
    path.line_to((c.x + s, c.y));
    path.line_to((c.x - s * 0.6, c.y + s));
    path.close();
    canvas.draw_path(&path.detach(), &p);
}

/// Hit test at a point in logical coordinates. Returns the path from the deepest node up.
pub fn hit_test(scene: &Scene, x: f32, y: f32) -> Vec<Tag> {
    let mut path = Vec::new();
    hit_node(scene, crate::scene::ROOT, Point::new(x, y), &mut path);
    path
}

fn hit_node(scene: &Scene, tag: Tag, p: Point, path: &mut Vec<Tag>) -> bool {
    let Some(node) = scene.nodes.get(&tag) else {
        return false;
    };
    let pe = node.style.pointer_events;
    if pe == PointerEvents::None || node.style.display_none || node.kind == Kind::RawText {
        return false;
    }
    let Some(inv) = node.world.invert() else {
        return false;
    };
    let local = inv.map_point(p);
    let [_, _, w, h] = node.layout;
    let inside = local.x >= 0.0 && local.y >= 0.0 && local.x < w && local.y < h;
    if node.style.overflow_hidden && !inside {
        return false;
    }
    if pe != PointerEvents::BoxOnly {
        for c in drawn_children(scene, tag).iter().rev() {
            if hit_node(scene, *c, p, path) {
                path.push(tag);
                return true;
            }
        }
    }
    if inside && pe != PointerEvents::BoxNone {
        path.push(tag);
        return true;
    }
    false
}

/// Page position of a node: the world-space bounding box of its layout rect.
pub fn page_rect(node: &Node) -> Rect {
    let [_, _, w, h] = node.layout;
    node.world.map_rect(Rect::from_wh(w, h)).0
}
