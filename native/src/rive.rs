//! Rive nodes (rive-react-native contract; Rive's web runtime is the behaviour to match),
//! played with the Rive C++ runtime (native/rive/shim.cpp) and drawn with Skia.
//!
//! - JS sends one JSON prop, `riveSource`: url, fit, alignment, artboard, animation and state
//!   machine names, autoplay. A worker thread reads and imports the file; the result comes back
//!   as `Msg::Rive`.
//! - The render thread owns the players. `tick` advances what plays to the present time of the
//!   frame. A player stops asking for frames when nothing plays and its state machines settle;
//!   input, a command or a prop change wakes it.
//! - Drawing: the shim calls back into the `lintel_rive_*` functions below for paths,
//!   gradients and images, and into a `Canvas` for each draw.
//! - Commands: play, pause, stop, reset, fireState, setInputState, setTextRunValue, with
//!   string arguments.
//! - Events (`EV_RIVE`): ops `[EV, tag, kind, str1, str2]`, nums `[a]`. Kinds below.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::thread;

use crossbeam_channel::Sender;
use skia_safe::gradient::{shaders, Colors, Gradient, Interpolation};
use skia_safe::{
    image::CachingHint, images, vertices::VertexMode, AlphaType, BlendMode, Canvas, ClipOp, Color,
    Color4f, ColorType, Data, FilterMode, Image, ImageInfo, Matrix, MipmapMode, Paint, PaintCap,
    PaintJoin, PaintStyle, Path, PathBuilder, PathFillType, Point, Rect, SamplingOptions, Shader,
    TileMode, Vertices,
};

use crate::render::{EventBatch, Msg};
use crate::scene::{Scene, Tag};

pub const PLAY: u32 = 1;
pub const PAUSE: u32 = 2;
pub const STOP: u32 = 3;
pub const LOOP_END: u32 = 4;
pub const STATE_CHANGED: u32 = 5;
pub const ERROR: u32 = 6;
/// A Rive event; str1 is its JSON (`{ type, name, delay, url?, target?, properties }`).
pub const RIVE_EVENT: u32 = 7;

// --- The shim (native/rive/shim.cpp) ---

#[repr(C)]
struct RivePaint {
    fill: u32,
    color: u32,
    thickness: f32,
    join: u32,
    cap: u32,
    blend: u32,
    shader: *mut c_void,
    shader_transform: [f32; 6],
    opacity: f32,
}

#[repr(C)]
struct RiveCanvas {
    ctx: *mut c_void,
    save: extern "C" fn(*mut c_void),
    restore: extern "C" fn(*mut c_void),
    transform: extern "C" fn(*mut c_void, *const f32),
    draw_path: extern "C" fn(*mut c_void, *mut c_void, *const RivePaint),
    clip_path: extern "C" fn(*mut c_void, *mut c_void),
    draw_image: extern "C" fn(*mut c_void, *mut c_void, u32, f32),
    #[allow(clippy::type_complexity)]
    draw_image_mesh: extern "C" fn(
        *mut c_void,
        *mut c_void,
        *const f32,
        *const f32,
        u32,
        *const u16,
        u32,
        u32,
        f32,
    ),
}

#[repr(C)]
struct RawFile(c_void);
#[repr(C)]
struct RawArtboard(c_void);
#[repr(C)]
struct RawAnimation(c_void);
#[repr(C)]
struct RawStateMachine(c_void);

extern "C" {
    fn lintel_rive_file_import(bytes: *const u8, len: usize, result: *mut i32) -> *mut RawFile;
    fn lintel_rive_file_free(f: *mut RawFile);
    fn lintel_rive_artboard_new(f: *mut RawFile, name: *const c_char) -> *mut RawArtboard;
    fn lintel_rive_artboard_free(a: *mut RawArtboard);
    fn lintel_rive_artboard_animation_count(a: *mut RawArtboard) -> usize;
    fn lintel_rive_artboard_animation_name(a: *mut RawArtboard, i: usize) -> *const c_char;
    fn lintel_rive_artboard_state_machine_count(a: *mut RawArtboard) -> usize;
    fn lintel_rive_artboard_state_machine_name(a: *mut RawArtboard, i: usize) -> *const c_char;
    fn lintel_rive_artboard_set_size(a: *mut RawArtboard, w: f32, h: f32);
    fn lintel_rive_artboard_advance(a: *mut RawArtboard, secs: f32) -> bool;
    fn lintel_rive_artboard_draw(
        a: *mut RawArtboard,
        canvas: *const RiveCanvas,
        fit: u32,
        ax: f32,
        ay: f32,
        w: f32,
        h: f32,
    );
    fn lintel_rive_artboard_to_local(
        a: *mut RawArtboard,
        fit: u32,
        ax: f32,
        ay: f32,
        w: f32,
        h: f32,
        x: *mut f32,
        y: *mut f32,
    ) -> bool;
    fn lintel_rive_artboard_set_text_run(
        a: *mut RawArtboard,
        name: *const c_char,
        text: *const c_char,
    ) -> bool;
    fn lintel_rive_animation_new(a: *mut RawArtboard, name: *const c_char) -> *mut RawAnimation;
    fn lintel_rive_animation_free(anim: *mut RawAnimation);
    fn lintel_rive_animation_advance(anim: *mut RawAnimation, secs: f32, looped: *mut bool)
        -> bool;
    fn lintel_rive_animation_loop(anim: *mut RawAnimation) -> i32;
    fn lintel_rive_animation_set_loop(anim: *mut RawAnimation, loop_: i32);
    fn lintel_rive_animation_set_direction(anim: *mut RawAnimation, direction: i32);
    fn lintel_rive_state_machine_new(
        a: *mut RawArtboard,
        name: *const c_char,
    ) -> *mut RawStateMachine;
    fn lintel_rive_state_machine_free(sm: *mut RawStateMachine);
    fn lintel_rive_state_machine_advance(sm: *mut RawStateMachine, secs: f32) -> bool;
    fn lintel_rive_state_machine_state_changed_count(sm: *mut RawStateMachine) -> usize;
    fn lintel_rive_state_machine_state_changed_name(
        sm: *mut RawStateMachine,
        i: usize,
    ) -> *const c_char;
    fn lintel_rive_state_machine_event_count(sm: *mut RawStateMachine) -> usize;
    fn lintel_rive_state_machine_event_json(sm: *mut RawStateMachine, i: usize) -> *const c_char;
    fn lintel_rive_state_machine_set_bool(
        sm: *mut RawStateMachine,
        name: *const c_char,
        v: bool,
    ) -> bool;
    fn lintel_rive_state_machine_set_number(
        sm: *mut RawStateMachine,
        name: *const c_char,
        v: f32,
    ) -> bool;
    fn lintel_rive_state_machine_fire(sm: *mut RawStateMachine, name: *const c_char) -> bool;
    fn lintel_rive_state_machine_pointer(
        sm: *mut RawStateMachine,
        phase: i32,
        x: f32,
        y: f32,
        id: i32,
    ) -> i32;
}

/// A string the shim returned (valid until its next call that returns one).
fn shim_str(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

fn c_string(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap()
}

// --- Drawing objects the shim asks for ---

#[no_mangle]
extern "C" fn lintel_rive_path_new(
    verbs: *const u8,
    verb_count: usize,
    points: *const f32,
    point_count: usize,
    fill_rule: u32,
) -> *mut c_void {
    let verbs = unsafe { slice(verbs, verb_count) };
    let pts = unsafe { slice(points, point_count * 2) };
    let mut b = PathBuilder::new();
    let mut i = 0;
    let mut pt = || {
        let p = Point::new(
            pts.get(i).copied().unwrap_or(0.0),
            pts.get(i + 1).copied().unwrap_or(0.0),
        );
        i += 2;
        p
    };
    // rive::PathVerb, which has Skia's values.
    for &v in verbs {
        match v {
            0 => {
                b.move_to(pt());
            }
            1 => {
                b.line_to(pt());
            }
            2 => {
                let (a, c) = (pt(), pt());
                b.quad_to(a, c);
            }
            4 => {
                let (a, c, d) = (pt(), pt(), pt());
                b.cubic_to(a, c, d);
            }
            5 => {
                b.close();
            }
            _ => {}
        }
    }
    // rive::FillRule: nonZero, evenOdd, clockwise (no Skia equivalent; non-zero is closest).
    b.set_fill_type(if fill_rule == 1 {
        PathFillType::EvenOdd
    } else {
        PathFillType::Winding
    });
    Box::into_raw(Box::new(b.detach())) as *mut c_void
}

#[no_mangle]
extern "C" fn lintel_rive_path_free(path: *mut c_void) {
    if !path.is_null() {
        drop(unsafe { Box::from_raw(path as *mut Path) });
    }
}

#[no_mangle]
extern "C" fn lintel_rive_shader_new(
    kind: u32,
    params: *const f32,
    colors: *const u32,
    stops: *const f32,
    count: usize,
) -> *mut c_void {
    let colors: Vec<Color4f> = unsafe { slice(colors, count) }
        .iter()
        .map(|&c| Color4f::from(Color::new(c)))
        .collect();
    let stops = unsafe { slice(stops, count) };
    let gradient = Gradient::new(
        Colors::new(&colors, Some(stops), TileMode::Clamp, None),
        Interpolation::default(),
    );
    let shader = if kind == 0 {
        let p = unsafe { slice(params, 4) };
        shaders::linear_gradient(((p[0], p[1]), (p[2], p[3])), &gradient, None)
    } else {
        let p = unsafe { slice(params, 3) };
        shaders::radial_gradient(((p[0], p[1]), p[2]), &gradient, None)
    };
    match shader {
        Some(s) => Box::into_raw(Box::new(s)) as *mut c_void,
        None => std::ptr::null_mut(),
    }
}

#[no_mangle]
extern "C" fn lintel_rive_shader_free(shader: *mut c_void) {
    if !shader.is_null() {
        drop(unsafe { Box::from_raw(shader as *mut Shader) });
    }
}

#[no_mangle]
extern "C" fn lintel_rive_image_decode(
    bytes: *const u8,
    len: usize,
    width: *mut i32,
    height: *mut i32,
) -> *mut c_void {
    let data = Data::new_copy(unsafe { slice(bytes, len) });
    // Decoded now: during import this is the load thread, so the first frame does not decode.
    let Some(image) = images::deferred_from_encoded_data(data, None)
        .and_then(|lazy| lazy.make_raster_image(None, CachingHint::Allow))
    else {
        return std::ptr::null_mut();
    };
    unsafe {
        *width = image.width();
        *height = image.height();
    }
    Box::into_raw(Box::new(image)) as *mut c_void
}

#[no_mangle]
extern "C" fn lintel_rive_image_from_pixels(
    width: u32,
    height: u32,
    rgba_premul: *const u8,
) -> *mut c_void {
    let len = width as usize * height as usize * 4;
    let info = ImageInfo::new(
        (width as i32, height as i32),
        ColorType::RGBA8888,
        AlphaType::Premul,
        None,
    );
    let data = Data::new_copy(unsafe { slice(rgba_premul, len) });
    match images::raster_from_data(&info, data, width as usize * 4) {
        Some(image) => Box::into_raw(Box::new(image)) as *mut c_void,
        None => std::ptr::null_mut(),
    }
}

#[no_mangle]
extern "C" fn lintel_rive_image_free(image: *mut c_void) {
    if !image.is_null() {
        drop(unsafe { Box::from_raw(image as *mut Image) });
    }
}

/// A slice from the shim; empty for a null pointer.
unsafe fn slice<'a, T>(p: *const T, n: usize) -> &'a [T] {
    if p.is_null() || n == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(p, n)
    }
}

// --- The canvas the shim draws into ---

fn canvas<'a>(ctx: *mut c_void) -> &'a Canvas {
    unsafe { &*(ctx as *const Canvas) }
}

extern "C" fn cb_save(ctx: *mut c_void) {
    canvas(ctx).save();
}

extern "C" fn cb_restore(ctx: *mut c_void) {
    canvas(ctx).restore();
}

/// rive::Mat2D: [xx, xy, yx, yy, tx, ty] (x' = xx·x + yx·y + tx).
fn matrix(m: &[f32]) -> Matrix {
    Matrix::new_all(m[0], m[2], m[4], m[1], m[3], m[5], 0.0, 0.0, 1.0)
}

extern "C" fn cb_transform(ctx: *mut c_void, m: *const f32) {
    canvas(ctx).concat(&matrix(unsafe { slice(m, 6) }));
}

fn blend(mode: u32) -> BlendMode {
    // rive::BlendMode has SkBlendMode's values.
    match mode {
        12 => BlendMode::Plus,
        14 => BlendMode::Screen,
        15 => BlendMode::Overlay,
        16 => BlendMode::Darken,
        17 => BlendMode::Lighten,
        18 => BlendMode::ColorDodge,
        19 => BlendMode::ColorBurn,
        20 => BlendMode::HardLight,
        21 => BlendMode::SoftLight,
        22 => BlendMode::Difference,
        23 => BlendMode::Exclusion,
        24 => BlendMode::Multiply,
        25 => BlendMode::Hue,
        26 => BlendMode::Saturation,
        27 => BlendMode::Color,
        28 => BlendMode::Luminosity,
        _ => BlendMode::SrcOver,
    }
}

extern "C" fn cb_draw_path(ctx: *mut c_void, path: *mut c_void, p: *const RivePaint) {
    if path.is_null() || p.is_null() {
        return;
    }
    let (path, p) = unsafe { (&*(path as *const Path), &*p) };
    let mut paint = Paint::default();
    paint.set_anti_alias(true);
    paint.set_blend_mode(blend(p.blend));
    if p.fill == 1 {
        paint.set_style(PaintStyle::Fill);
    } else {
        paint.set_style(PaintStyle::Stroke);
        paint.set_stroke_width(p.thickness);
        paint.set_stroke_join(match p.join {
            1 => PaintJoin::Round,
            2 => PaintJoin::Bevel,
            _ => PaintJoin::Miter,
        });
        paint.set_stroke_cap(match p.cap {
            1 => PaintCap::Round,
            2 => PaintCap::Square,
            _ => PaintCap::Butt,
        });
    }
    if p.shader.is_null() {
        let c = Color::new(p.color);
        paint.set_color(c.with_a((c.a() as f32 * p.opacity).round() as u8));
    } else {
        let shader = unsafe { &*(p.shader as *const Shader) };
        let m = matrix(&p.shader_transform);
        paint.set_shader(if m.is_identity() {
            shader.clone()
        } else {
            shader.with_local_matrix(&m)
        });
        paint.set_alpha_f(p.opacity);
    }
    canvas(ctx).draw_path(path, &paint);
}

extern "C" fn cb_clip_path(ctx: *mut c_void, path: *mut c_void) {
    if !path.is_null() {
        let path = unsafe { &*(path as *const Path) };
        canvas(ctx).clip_path(path, ClipOp::Intersect, true);
    }
}

fn image_paint(mode: u32, opacity: f32) -> Paint {
    let mut paint = Paint::default();
    paint.set_anti_alias(true);
    paint.set_blend_mode(blend(mode));
    paint.set_alpha_f(opacity);
    paint
}

fn sampling() -> SamplingOptions {
    SamplingOptions::new(FilterMode::Linear, MipmapMode::None)
}

extern "C" fn cb_draw_image(ctx: *mut c_void, image: *mut c_void, mode: u32, opacity: f32) {
    if image.is_null() {
        return;
    }
    let image = unsafe { &*(image as *const Image) };
    let paint = image_paint(mode, opacity);
    canvas(ctx).draw_image_with_sampling_options(
        image,
        Point::new(0.0, 0.0),
        sampling(),
        Some(&paint),
    );
}

#[allow(clippy::too_many_arguments)]
extern "C" fn cb_draw_image_mesh(
    ctx: *mut c_void,
    image: *mut c_void,
    vertices: *const f32,
    uvs: *const f32,
    vertex_count: u32,
    indices: *const u16,
    index_count: u32,
    mode: u32,
    opacity: f32,
) {
    if image.is_null() {
        return;
    }
    let image = unsafe { &*(image as *const Image) };
    let n = vertex_count as usize;
    let (v, uv) = unsafe { (slice(vertices, n * 2), slice(uvs, n * 2)) };
    let (w, h) = (image.width() as f32, image.height() as f32);
    let positions: Vec<Point> = v.chunks_exact(2).map(|c| Point::new(c[0], c[1])).collect();
    // UVs are 0 to 1; the image shader samples in pixels.
    let texs: Vec<Point> = uv
        .chunks_exact(2)
        .map(|c| Point::new(c[0] * w, c[1] * h))
        .collect();
    if positions.len() != n || texs.len() != n {
        return;
    }
    let colors = vec![Color::WHITE; n];
    let indices = unsafe { slice(indices, index_count as usize) };
    let mesh = Vertices::new_copy(
        VertexMode::Triangles,
        &positions,
        &texs,
        &colors,
        Some(indices),
    );
    let mut paint = image_paint(mode, opacity);
    paint.set_shader(image.to_shader(None, sampling(), None));
    canvas(ctx).draw_vertices(&mesh, BlendMode::Modulate, &paint);
}

// --- Players ---

/// An imported file (immutable; moved from the import thread to the render thread once).
struct File(*mut RawFile);
unsafe impl Send for File {}

impl Drop for File {
    fn drop(&mut self) {
        unsafe { lintel_rive_file_free(self.0) }
    }
}

struct Artboard(*mut RawArtboard);

impl Drop for Artboard {
    fn drop(&mut self) {
        unsafe { lintel_rive_artboard_free(self.0) }
    }
}

struct Animation {
    name: String,
    raw: *mut RawAnimation,
    playing: bool,
}

impl Drop for Animation {
    fn drop(&mut self) {
        unsafe { lintel_rive_animation_free(self.raw) }
    }
}

struct StateMachine {
    name: String,
    raw: *mut RawStateMachine,
    playing: bool,
}

impl Drop for StateMachine {
    fn drop(&mut self) {
        unsafe { lintel_rive_state_machine_free(self.raw) }
    }
}

/// The `riveSource` prop.
#[derive(Clone, Default, PartialEq)]
struct Config {
    url: String,
    /// rive::Fit: fill, contain, cover, fitWidth, fitHeight, none, scaleDown, layout.
    fit: u32,
    /// rive::Alignment, -1 to 1 on each axis.
    align: (f32, f32),
    artboard: Option<String>,
    animation: Option<String>,
    state_machine: Option<String>,
    autoplay: bool,
}

impl Config {
    fn parse(json: &str) -> Config {
        let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
        let s = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_str())
                .filter(|x| !x.is_empty())
                .map(str::to_string)
        };
        let fit = match s("fit").as_deref() {
            Some("fill") => 0,
            Some("cover") => 2,
            Some("fitWidth") => 3,
            Some("fitHeight") => 4,
            Some("none") => 5,
            Some("scaleDown") => 6,
            Some("layout") => 7,
            _ => 1, // contain
        };
        let align = match s("alignment").as_deref() {
            Some("topLeft") => (-1.0, -1.0),
            Some("topCenter") => (0.0, -1.0),
            Some("topRight") => (1.0, -1.0),
            Some("centerLeft") => (-1.0, 0.0),
            Some("centerRight") => (1.0, 0.0),
            Some("bottomLeft") => (-1.0, 1.0),
            Some("bottomCenter") => (0.0, 1.0),
            Some("bottomRight") => (1.0, 1.0),
            _ => (0.0, 0.0),
        };
        Config {
            url: s("url").unwrap_or_default(),
            fit,
            align,
            artboard: s("artboardName"),
            animation: s("animationName"),
            state_machine: s("stateMachineName"),
            autoplay: v.get("autoplay").and_then(|x| x.as_bool()).unwrap_or(true),
        }
    }

    /// Changes that need new instances (fit and alignment only repaint).
    fn same_instances(&self, o: &Config) -> bool {
        self.url == o.url
            && self.artboard == o.artboard
            && self.animation == o.animation
            && self.state_machine == o.state_machine
            && self.autoplay == o.autoplay
    }
}

const FIT_LAYOUT: u32 = 7;

pub struct Player {
    config: Config,
    generation: u64,
    file: Option<File>,
    artboard: Option<Artboard>,
    animations: Vec<Animation>,
    state_machines: Vec<StateMachine>,
    /// Present time of the last tick, ms. None when the next tick starts the clock.
    last_t: Option<f64>,
    /// Needs frames: something plays, or a state machine has not settled.
    active: bool,
    /// The view size the artboard was laid out for (fit `layout`).
    layout_size: std::cell::Cell<(f32, f32)>,
}

impl Player {
    fn new() -> Player {
        Player {
            config: Config::default(),
            generation: 0,
            file: None,
            artboard: None,
            animations: Vec::new(),
            state_machines: Vec::new(),
            last_t: None,
            active: false,
            layout_size: std::cell::Cell::new((0.0, 0.0)),
        }
    }

    fn wake(&mut self) {
        if !self.active {
            self.active = true;
            self.last_t = None;
        }
    }

    fn animation_names(&self) -> Vec<String> {
        let Some(a) = &self.artboard else {
            return Vec::new();
        };
        let n = unsafe { lintel_rive_artboard_animation_count(a.0) };
        (0..n)
            .map(|i| shim_str(unsafe { lintel_rive_artboard_animation_name(a.0, i) }))
            .collect()
    }

    fn state_machine_names(&self) -> Vec<String> {
        let Some(a) = &self.artboard else {
            return Vec::new();
        };
        let n = unsafe { lintel_rive_artboard_state_machine_count(a.0) };
        (0..n)
            .map(|i| shim_str(unsafe { lintel_rive_artboard_state_machine_name(a.0, i) }))
            .collect()
    }

    /// The instance for `name`, made when it is not there yet. Returns its index.
    fn animation(&mut self, name: &str) -> Option<usize> {
        if let Some(i) = self.animations.iter().position(|a| a.name == name) {
            return Some(i);
        }
        let a = self.artboard.as_ref()?;
        let raw = unsafe { lintel_rive_animation_new(a.0, c_string(name).as_ptr()) };
        if raw.is_null() {
            eprintln!("[lintel] rive: no animation '{name}'");
            return None;
        }
        self.animations.push(Animation {
            name: name.to_string(),
            raw,
            playing: false,
        });
        Some(self.animations.len() - 1)
    }

    fn state_machine(&mut self, name: &str) -> Option<usize> {
        if let Some(i) = self.state_machines.iter().position(|s| s.name == name) {
            return Some(i);
        }
        let a = self.artboard.as_ref()?;
        let raw = unsafe { lintel_rive_state_machine_new(a.0, c_string(name).as_ptr()) };
        if raw.is_null() {
            eprintln!("[lintel] rive: no state machine '{name}'");
            return None;
        }
        self.state_machines.push(StateMachine {
            name: name.to_string(),
            raw,
            playing: false,
        });
        Some(self.state_machines.len() - 1)
    }

    /// New artboard and instances, as the web runtime starts a file: the named animation and
    /// state machine, or else the first animation (or the first state machine). Then, when no
    /// state machine is named, every state machine plays, so their listeners work.
    fn start(&mut self, tag: Tag, events: &mut EventBatch) {
        self.animations.clear();
        self.state_machines.clear();
        self.artboard = None;
        let Some(file) = &self.file else {
            return;
        };
        let name = self.config.artboard.as_deref().map(c_string);
        let raw = unsafe {
            lintel_rive_artboard_new(
                file.0,
                name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr()),
            )
        };
        if raw.is_null() {
            event(
                events,
                tag,
                ERROR,
                0.0,
                "Invalid artboard name or no default artboard",
                "",
            );
            return;
        }
        self.artboard = Some(Artboard(raw));
        self.layout_size.set((0.0, 0.0));
        let autoplay = self.config.autoplay;
        let mut started = Vec::new();
        match (
            self.config.animation.clone(),
            self.config.state_machine.clone(),
        ) {
            (None, None) => {
                if let Some(first) = self.animation_names().into_iter().next() {
                    if let Some(i) = self.animation(&first) {
                        self.animations[i].playing = autoplay;
                        started.push((first, false));
                    }
                } else if let Some(first) = self.state_machine_names().into_iter().next() {
                    if let Some(i) = self.state_machine(&first) {
                        self.state_machines[i].playing = autoplay;
                        started.push((first, true));
                    }
                }
            }
            (animation, state_machine) => {
                if let Some(name) = animation {
                    if let Some(i) = self.animation(&name) {
                        self.animations[i].playing = autoplay;
                        started.push((name, false));
                    }
                }
                if let Some(name) = state_machine {
                    if let Some(i) = self.state_machine(&name) {
                        self.state_machines[i].playing = autoplay;
                        started.push((name, true));
                    }
                }
            }
        }
        // The first pose, also of an animation that does not play yet (the web runtime draws it).
        for anim in &self.animations {
            let mut looped = false;
            unsafe { lintel_rive_animation_advance(anim.raw, 0.0, &mut looped) };
        }
        let kind = if autoplay { PLAY } else { PAUSE };
        for (name, sm) in started {
            event(events, tag, kind, sm as u32 as f64, &name, "");
        }
        if self.config.state_machine.is_none() {
            for name in self.state_machine_names() {
                self.play_state_machine(tag, &name, events);
            }
        }
        self.wake();
    }

    fn play_state_machine(&mut self, tag: Tag, name: &str, events: &mut EventBatch) {
        if let Some(i) = self.state_machine(name) {
            self.state_machines[i].playing = true;
            event(events, tag, PLAY, 1.0, name, "");
            self.wake();
        }
    }

    /// The state machine that has `input`: the named one, else the
    /// one the props name, else the first state machine that has it (each one is started).
    fn with_input(
        &mut self,
        tag: Tag,
        sm: &str,
        events: &mut EventBatch,
        mut set: impl FnMut(*mut RawStateMachine) -> bool,
    ) -> bool {
        let target = Some(sm.to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| self.config.state_machine.clone());
        let mut candidates: Vec<String> = target.into_iter().collect();
        candidates.extend(self.state_machine_names());
        for name in candidates {
            let Some(i) = self.state_machine(&name) else {
                continue;
            };
            if set(self.state_machines[i].raw) {
                if !self.state_machines[i].playing {
                    self.play_state_machine(tag, &name, events);
                }
                self.wake();
                return true;
            }
        }
        false
    }

    pub fn paint(&self, canvas: &Canvas, rect: Rect) {
        let Some(a) = &self.artboard else {
            return;
        };
        let (w, h) = (rect.width(), rect.height());
        let c = &self.config;
        if c.fit == FIT_LAYOUT && self.layout_size.get() != (w, h) {
            // The artboard takes the view size; it lays out on this advance.
            self.layout_size.set((w, h));
            unsafe {
                lintel_rive_artboard_set_size(a.0, w, h);
                lintel_rive_artboard_advance(a.0, 0.0);
            }
        }
        canvas.save();
        canvas.clip_rect(rect, ClipOp::Intersect, true);
        canvas.translate((rect.left, rect.top));
        let target = RiveCanvas {
            ctx: canvas as *const Canvas as *mut c_void,
            save: cb_save,
            restore: cb_restore,
            transform: cb_transform,
            draw_path: cb_draw_path,
            clip_path: cb_clip_path,
            draw_image: cb_draw_image,
            draw_image_mesh: cb_draw_image_mesh,
        };
        unsafe { lintel_rive_artboard_draw(a.0, &target, c.fit, c.align.0, c.align.1, w, h) };
        canvas.restore();
    }
}

pub struct Rives {
    players: HashMap<Tag, Player>,
    tx: Sender<Msg>,
    next_generation: u64,
    /// The node the hovering mouse is over, for pointer exit.
    hovered: Option<Tag>,
}

/// An import result from the worker thread.
pub struct Loaded {
    tag: Tag,
    generation: u64,
    result: Result<File, String>,
}

impl Rives {
    pub fn new(tx: Sender<Msg>) -> Rives {
        Rives {
            players: HashMap::new(),
            tx,
            next_generation: 1,
            hovered: None,
        }
    }

    pub fn get(&self, tag: &Tag) -> Option<&Player> {
        self.players.get(tag)
    }

    pub fn has_players(&self) -> bool {
        !self.players.is_empty()
    }

    pub fn is_running(&self) -> bool {
        self.players
            .values()
            .any(|p| p.active && p.artboard.is_some())
    }

    /// A new `riveSource`. Loads the file when the URL changed; makes new instances when the
    /// names or autoplay changed. Returns true when the picture may have changed.
    pub fn source(&mut self, tag: Tag, json: &str, events: &mut EventBatch) -> bool {
        let config = Config::parse(json);
        let p = self.players.entry(tag).or_insert_with(Player::new);
        if p.config == config {
            return false;
        }
        let old = std::mem::replace(&mut p.config, config);
        if old.url != p.config.url {
            p.file = None;
            p.artboard = None;
            p.animations.clear();
            p.state_machines.clear();
            if !p.config.url.is_empty() {
                self.load(tag);
            }
        } else if !old.same_instances(&p.config) {
            p.start(tag, events);
        }
        true
    }

    fn load(&mut self, tag: Tag) {
        let generation = self.next_generation;
        self.next_generation += 1;
        let p = self.players.get_mut(&tag).unwrap();
        p.generation = generation;
        let url = p.config.url.clone();
        let tx = self.tx.clone();
        let spawned = thread::Builder::new()
            .name("rive-load".into())
            .spawn(move || {
                crate::os::set_thread_priority(crate::os::Priority::Background);
                let result = crate::image::load(&url).and_then(|bytes| {
                    let mut code = 0;
                    let raw =
                        unsafe { lintel_rive_file_import(bytes.as_ptr(), bytes.len(), &mut code) };
                    if raw.is_null() {
                        Err(match code {
                            1 => "Rive: unsupported file version".to_string(),
                            _ => "Rive: the file is malformed".to_string(),
                        })
                    } else {
                        Ok(File(raw))
                    }
                });
                let _ = tx.send(Msg::Rive(Loaded {
                    tag,
                    generation,
                    result,
                }));
            });
        if let Err(e) = spawned {
            eprintln!("[lintel] rive: cannot start the load thread: {e}");
        }
    }

    /// An import result. Returns true when the picture changed.
    pub fn loaded(&mut self, l: Loaded, events: &mut EventBatch) -> bool {
        let Some(p) = self.players.get_mut(&l.tag) else {
            return false;
        };
        if p.generation != l.generation {
            return false;
        }
        match l.result {
            Ok(file) => {
                p.file = Some(file);
                p.start(l.tag, events);
            }
            Err(message) => event(events, l.tag, ERROR, 0.0, &message, ""),
        }
        true
    }

    pub fn remove(&mut self, tag: Tag) {
        self.players.remove(&tag);
        if self.hovered == Some(tag) {
            self.hovered = None;
        }
    }

    /// Returns false when the tag is not a Rive node.
    pub fn command(
        &mut self,
        tag: Tag,
        name: &str,
        args: &[f64],
        strs: &[String],
        events: &mut EventBatch,
    ) -> bool {
        let Some(p) = self.players.get_mut(&tag) else {
            return false;
        };
        let s = |i: usize| strs.get(i).map(String::as_str).unwrap_or("");
        let arg = |i: usize| args.get(i).copied().unwrap_or(f64::NAN);
        match name {
            // play(name, loop, direction, isStateMachine): strs [name, loop, direction],
            // args [isStateMachine].
            "play" => {
                let target = s(0);
                if target.is_empty() {
                    // Everything instanced; the first animation when there is nothing.
                    if p.animations.is_empty() && p.state_machines.is_empty() {
                        if let Some(first) = p.animation_names().into_iter().next() {
                            p.animation(&first);
                        }
                    }
                    for a in p.animations.iter_mut() {
                        a.playing = true;
                        event(events, tag, PLAY, 0.0, &a.name, "");
                    }
                    for sm in p.state_machines.iter_mut() {
                        sm.playing = true;
                        event(events, tag, PLAY, 1.0, &sm.name, "");
                    }
                } else if arg(0) == 1.0 {
                    p.play_state_machine(tag, target, events);
                } else if let Some(i) = p.animation(target) {
                    let raw = p.animations[i].raw;
                    let loop_ = match s(1) {
                        "oneShot" => Some(0),
                        "loop" => Some(1),
                        "pingPong" => Some(2),
                        _ => None, // auto: the animation's own
                    };
                    unsafe {
                        if let Some(l) = loop_ {
                            lintel_rive_animation_set_loop(raw, l);
                        }
                        match s(2) {
                            "backwards" => lintel_rive_animation_set_direction(raw, -1),
                            "forwards" => lintel_rive_animation_set_direction(raw, 1),
                            _ => {}
                        }
                    }
                    p.animations[i].playing = true;
                    event(events, tag, PLAY, 0.0, target, "");
                }
                p.wake();
            }
            "pause" | "stop" => {
                let target = s(0);
                let kind = if name == "pause" { PAUSE } else { STOP };
                for a in p.animations.iter_mut() {
                    if target.is_empty() || a.name == target {
                        a.playing = false;
                        event(events, tag, kind, 0.0, &a.name, "");
                    }
                }
                for sm in p.state_machines.iter_mut() {
                    if target.is_empty() || sm.name == target {
                        sm.playing = false;
                        event(events, tag, kind, 1.0, &sm.name, "");
                    }
                }
                if kind == STOP {
                    // The web runtime drops a stopped instance.
                    p.animations
                        .retain(|a| !(target.is_empty() || a.name == target));
                    p.state_machines
                        .retain(|sm| !(target.is_empty() || sm.name == target));
                }
            }
            "reset" => p.start(tag, events),
            // fireState(stateMachine, input): strs [sm, input].
            "fireState" => {
                let input = c_string(s(1));
                let found = p.with_input(tag, s(0), events, |sm| unsafe {
                    lintel_rive_state_machine_fire(sm, input.as_ptr())
                });
                if !found {
                    eprintln!("[lintel] rive: no trigger '{}'", s(1));
                }
            }
            // setInputState(stateMachine, input, value): strs [sm, input], args [kind, value]
            // (kind 0 boolean, 1 number).
            "setInputState" => {
                let input = c_string(s(1));
                let (kind, value) = (arg(0), arg(1));
                let found = p.with_input(tag, s(0), events, |sm| unsafe {
                    if kind == 0.0 {
                        lintel_rive_state_machine_set_bool(sm, input.as_ptr(), value != 0.0)
                    } else {
                        lintel_rive_state_machine_set_number(sm, input.as_ptr(), value as f32)
                    }
                });
                if !found {
                    eprintln!("[lintel] rive: no input '{}'", s(1));
                }
            }
            // setTextRunValue(run, value): strs [run, value].
            "setTextRunValue" => {
                if let Some(a) = &p.artboard {
                    let (run, text) = (c_string(s(0)), c_string(s(1)));
                    if unsafe {
                        lintel_rive_artboard_set_text_run(a.0, run.as_ptr(), text.as_ptr())
                    } {
                        p.wake();
                    } else {
                        eprintln!("[lintel] rive: no text run '{}'", s(0));
                    }
                }
            }
            _ => {}
        }
        true
    }

    /// A pointer event (platform phases; 5 hover move, 6 leave) with its hit path. Goes to the
    /// state machines of the Rive node under it, in artboard coordinates. The JS responder
    /// still gets the event, as the web canvas lets it bubble.
    pub fn pointer(&mut self, scene: &Scene, phase: u32, id: u32, pos: [f32; 2], path: &[Tag]) {
        use crate::platform::{
            PHASE_CANCEL, PHASE_DOWN, PHASE_HOVER, PHASE_LEAVE, PHASE_MOVE, PHASE_UP,
        };
        let over = path.iter().copied().find(|t| self.players.contains_key(t));
        if self.hovered != over {
            if let Some(old) = self.hovered.take() {
                self.send(scene, old, 3, id, pos);
            }
            self.hovered = over;
        }
        let Some(tag) = over else {
            return;
        };
        let rive_phase = match phase {
            PHASE_DOWN => 0,
            PHASE_MOVE | PHASE_HOVER => 1,
            PHASE_UP => 2,
            PHASE_CANCEL | PHASE_LEAVE => 3,
            _ => return,
        };
        if phase == PHASE_LEAVE {
            self.hovered = None;
        }
        self.send(scene, tag, rive_phase, id, pos);
    }

    fn send(&mut self, scene: &Scene, tag: Tag, phase: i32, id: u32, pos: [f32; 2]) {
        let (Some(p), Some(node)) = (self.players.get_mut(&tag), scene.nodes.get(&tag)) else {
            return;
        };
        let (Some(a), Some(inv)) = (&p.artboard, node.world.invert()) else {
            return;
        };
        if p.state_machines.is_empty() {
            return;
        }
        let local = inv.map_point(Point::new(pos[0], pos[1]));
        let [_, _, w, h] = node.layout;
        let (mut x, mut y) = (local.x, local.y);
        let c = &p.config;
        if !unsafe {
            lintel_rive_artboard_to_local(a.0, c.fit, c.align.0, c.align.1, w, h, &mut x, &mut y)
        } {
            return;
        }
        for sm in p.state_machines.iter().filter(|s| s.playing) {
            unsafe { lintel_rive_state_machine_pointer(sm.raw, phase, x, y, id as i32) };
        }
        p.wake();
    }

    /// Advance what plays to `t_ms` (the predicted present time). Returns true when a frame
    /// changed.
    pub fn tick(&mut self, t_ms: f64, events: &mut EventBatch) -> bool {
        let mut changed = false;
        for (&tag, p) in self.players.iter_mut() {
            if !p.active {
                continue;
            }
            let Some(a) = p.artboard.as_ref().map(|a| a.0) else {
                p.active = false;
                continue;
            };
            let dt = p
                .last_t
                .map_or(0.0, |last| ((t_ms - last) / 1000.0).max(0.0)) as f32;
            p.last_t = Some(t_ms);
            let mut more = false;
            let mut ended = Vec::new();
            for anim in p.animations.iter_mut().filter(|a| a.playing) {
                let mut looped = false;
                let going = unsafe { lintel_rive_animation_advance(anim.raw, dt, &mut looped) };
                if looped {
                    let mode = unsafe { lintel_rive_animation_loop(anim.raw) };
                    let mode = ["oneShot", "loop", "pingPong"]
                        .get(mode as usize)
                        .copied()
                        .unwrap_or("loop");
                    event(events, tag, LOOP_END, 0.0, &anim.name, mode);
                }
                if going {
                    more = true;
                } else {
                    // A one-shot at its end stops, as on the web.
                    anim.playing = false;
                    ended.push(anim.name.clone());
                }
            }
            for name in ended {
                event(events, tag, STOP, 0.0, &name, "");
                p.animations.retain(|x| x.name != name);
            }
            for sm in p.state_machines.iter().filter(|s| s.playing) {
                if unsafe { lintel_rive_state_machine_advance(sm.raw, dt) } {
                    more = true;
                }
                let n = unsafe { lintel_rive_state_machine_state_changed_count(sm.raw) };
                for i in 0..n {
                    let state = shim_str(unsafe {
                        lintel_rive_state_machine_state_changed_name(sm.raw, i)
                    });
                    event(events, tag, STATE_CHANGED, 0.0, &sm.name, &state);
                }
                let n = unsafe { lintel_rive_state_machine_event_count(sm.raw) };
                for i in 0..n {
                    let json = shim_str(unsafe { lintel_rive_state_machine_event_json(sm.raw, i) });
                    event(events, tag, RIVE_EVENT, 0.0, &json, "");
                }
            }
            if unsafe { lintel_rive_artboard_advance(a, dt) } {
                more = true;
            }
            changed = true;
            if !more {
                p.active = false;
            }
        }
        changed
    }
}

fn event(events: &mut EventBatch, tag: Tag, kind: u32, a: f64, s1: &str, s2: &str) {
    events.rive(tag, kind, a, s1, s2);
}
