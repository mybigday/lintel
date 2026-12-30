//! WebGL 2 for expo-gl's GLView (§11.9).
//!
//! Each GLView owns a GL context on the app (JS) thread. It is in the share group of the render
//! thread's context, so the textures it draws are the render thread's textures too. The JS side
//! (`src/gl/webgl2.js`) gives three.js a WebGL2RenderingContext over the flat functions here.
//!
//! The WebGL default framebuffer is our framebuffer (`Fb::draw`, multisampled with `antialias`).
//! `endFrameEXP()` (`gl_end_frame`) resolves it into one of three textures, fences the GL
//! commands and hands the texture to the render thread. The render thread waits for that fence
//! on the GPU, draws the texture into the scene as a Skia image, and fences its own use of it;
//! the app thread waits for that fence before it draws into the texture again. Textures that
//! a resize or a destroyed context retires are deleted by the render thread, after it has dropped
//! its images of them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use glow::HasContext;
use glutin::config::Config;
use glutin::context::{
    AsRawContext, ContextApi, ContextAttributesBuilder, NotCurrentContext, PossiblyCurrentContext,
    RawContext,
};
use glutin::display::{Display, GlDisplay};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use raw_window_handle::RawWindowHandle;
use skia_safe::{gpu, AlphaType, ColorType, Image};

use crate::scene::Tag;

const FRAMEBUFFER: u32 = 0x8D40;
const READ_FRAMEBUFFER: u32 = 0x8CA8;
const DRAW_FRAMEBUFFER: u32 = 0x8CA9;
const RENDERBUFFER: u32 = 0x8D41;
const TEXTURE_2D: u32 = 0x0DE1;
const COLOR_ATTACHMENT0: u32 = 0x8CE0;
const DEPTH_ATTACHMENT: u32 = 0x8D00;
const STENCIL_ATTACHMENT: u32 = 0x8D20;
const DEPTH_STENCIL_ATTACHMENT: u32 = 0x821A;
const BACK: u32 = 0x0405;
const COLOR: u32 = 0x1800;
const DEPTH: u32 = 0x1801;
const STENCIL: u32 = 0x1802;
const RGBA8: u32 = 0x8058;
const RGBA: u32 = 0x1908;
const UNSIGNED_BYTE: u32 = 0x1401;
const SCISSOR_TEST: u32 = 0x0C11;
const RASTERIZER_DISCARD: u32 = 0x8C89;
const FRAMEBUFFER_BINDING: u32 = 0x8CA6;
const READ_FRAMEBUFFER_BINDING: u32 = 0x8CAA;
const RENDERBUFFER_BINDING: u32 = 0x8CA7;
const TEXTURE_BINDING_2D: u32 = 0x8069;
const ACTIVE_TEXTURE: u32 = 0x84E0;
const COLOR_BUFFER_BIT: u32 = 0x4000;
const NEAREST: u32 = 0x2600;
const LINEAR: i32 = 0x2601;
const CLAMP_TO_EDGE: i32 = 0x812F;
const SYNC_GPU_COMMANDS_COMPLETE: u32 = 0x9117;
const TIMEOUT_IGNORED: u64 = u64::MAX;
const UNPACK_ALIGNMENT: u32 = 0x0CF5;
const UNPACK_FLIP_Y_WEBGL: u32 = 0x9240;
const UNPACK_PREMULTIPLY_ALPHA_WEBGL: u32 = 0x9241;
const UNPACK_COLORSPACE_CONVERSION_WEBGL: u32 = 0x9243;
const MAX_SAMPLES: u32 = 0x8D57;
const ELEMENT_ARRAY_BUFFER_BINDING: u32 = 0x8895;

/// The swap chain length: the texture the render thread shows, the one it may still be
/// drawing from, and one to draw into.
const CHAIN: usize = 3;

// ---------------------------------------------------------------------------------------------
// The share group: published by the render thread, used by the app thread.

struct ShareRoot {
    display: Display,
    config: Config,
    raw: RawContext,
    api: ContextApi,
    /// The window: WGL makes a context current only with a device context (see `DC`).
    #[cfg_attr(not(windows), allow(dead_code))]
    window: RawWindowHandle,
}
// SAFETY: the EGL/GLX display and config are thread safe; the raw context handle is only passed
// to the driver as the share context of a new context, which EGL and GLX allow from any thread.
unsafe impl Send for ShareRoot {}

static SHARE: Mutex<Option<ShareRoot>> = Mutex::new(None);

struct RawShare(RawContext);
impl AsRawContext for RawShare {
    fn raw_context(&self) -> RawContext {
        self.0
    }
}

/// Called by the render thread once its context is current: WebGL contexts can now be made.
pub fn publish_share(
    display: &Display,
    config: &Config,
    context: &PossiblyCurrentContext,
    window: RawWindowHandle,
) {
    use glutin::context::GlContext;
    *SHARE.lock().unwrap() = Some(ShareRoot {
        display: display.clone(),
        config: config.clone(),
        raw: context.raw_context(),
        api: context.context_api(),
        window,
    });
}

/// Called by the render thread before its context goes.
pub fn retract_share() {
    SHARE.lock().unwrap().take();
}

// ---------------------------------------------------------------------------------------------
// The swap chain, shared by the app thread (writer) and the render thread (reader).

#[derive(Default)]
struct Chain {
    /// Bumped when the textures change (a resize).
    gen: u32,
    tex: [u32; CHAIN],
    size: (i32, i32),
    alpha: bool,
    /// The newest finished texture and the fence of the commands that drew it.
    front: Option<usize>,
    front_fence: usize,
    /// The texture the render thread drew last, and per texture the fence of that use.
    sampled: Option<usize>,
    release: [usize; CHAIN],
    /// The generation the render thread has seen; it drops its images of older textures.
    render_gen: u32,
    /// Textures to delete once the render thread has seen a newer generation.
    retired: Vec<u32>,
    /// The context is gone: the render thread deletes the rest and forgets the chain.
    destroyed: bool,
}

static CHAINS: Mutex<Option<HashMap<u32, Arc<Mutex<Chain>>>>> = Mutex::new(None);

fn chains<T>(f: impl FnOnce(&mut HashMap<u32, Arc<Mutex<Chain>>>) -> T) -> T {
    let mut guard = CHAINS.lock().unwrap();
    f(guard.get_or_insert_with(HashMap::new))
}

fn fence_ptr(f: glow::NativeFence) -> usize {
    f.0 as usize
}
fn fence_of(p: usize) -> glow::NativeFence {
    glow::NativeFence(p as _)
}

// ---------------------------------------------------------------------------------------------
// The render thread's side.

/// The images of the GLView textures for one frame, and the fences of their use.
pub struct RenderGl {
    gl: glow::Context,
    /// Per context: the generation and the Skia image of each texture.
    images: HashMap<u32, (u32, [Option<Image>; CHAIN])>,
    drawn: Vec<(Arc<Mutex<Chain>>, usize)>,
}

impl RenderGl {
    pub fn new(display: &Display) -> Self {
        let gl = unsafe {
            glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name))
        };
        RenderGl {
            gl,
            images: HashMap::new(),
            drawn: Vec::new(),
        }
    }

    /// The newest frame of each GLView node, as a Skia image. Call with the render context
    /// current, before painting.
    pub fn frames(
        &mut self,
        gr: &mut gpu::DirectContext,
        views: impl Iterator<Item = (Tag, u32)>,
    ) -> HashMap<Tag, Image> {
        let mut out = HashMap::new();
        let mut deleted = false;
        let all: Vec<(u32, Arc<Mutex<Chain>>)> =
            chains(|c| c.iter().map(|(k, v)| (*k, v.clone())).collect());
        // Retired textures and destroyed chains first: no image of them may outlive this.
        for (id, chain) in &all {
            let mut st = chain.lock().unwrap();
            if st.destroyed {
                self.images.remove(id);
                let tex = st.tex;
                for t in tex.into_iter().chain(st.retired.drain(..)) {
                    if let Some(t) = NonZeroU32::new(t) {
                        unsafe { self.gl.delete_texture(glow::NativeTexture(t)) };
                        deleted = true;
                    }
                }
                for f in std::mem::take(&mut st.release)
                    .into_iter()
                    .chain([std::mem::take(&mut st.front_fence)])
                {
                    if f != 0 {
                        unsafe { self.gl.delete_sync(fence_of(f)) };
                    }
                }
                drop(st);
                chains(|c| c.remove(id));
                continue;
            }
            if st.render_gen != st.gen {
                self.images.remove(id);
                st.render_gen = st.gen;
                st.sampled = None;
                for t in st.retired.drain(..) {
                    if let Some(t) = NonZeroU32::new(t) {
                        unsafe { self.gl.delete_texture(glow::NativeTexture(t)) };
                        deleted = true;
                    }
                }
            }
        }
        if deleted {
            // A deleted texture may have been bound in this context behind Skia's back.
            gr.reset(None);
        }
        for (tag, id) in views {
            let Some((_, chain)) = all.iter().find(|(k, _)| *k == id) else {
                continue;
            };
            let mut st = chain.lock().unwrap();
            if st.destroyed {
                continue;
            }
            let Some(front) = st.front else { continue };
            if st.front_fence != 0 {
                unsafe {
                    self.gl
                        .wait_sync(fence_of(st.front_fence), 0, TIMEOUT_IGNORED);
                    self.gl.delete_sync(fence_of(st.front_fence));
                }
                st.front_fence = 0;
            }
            st.sampled = Some(front);
            let entry = self
                .images
                .entry(id)
                .or_insert_with(|| (st.gen, Default::default()));
            if entry.0 != st.gen {
                *entry = (st.gen, Default::default());
            }
            if entry.1[front].is_none() {
                entry.1[front] = borrow(gr, st.tex[front], st.size, st.alpha);
            }
            if let Some(img) = &entry.1[front] {
                out.insert(tag, img.clone());
                self.drawn.push((chain.clone(), front));
            }
        }
        out
    }

    /// After the frame is submitted: fence the render thread's use of each texture it drew.
    pub fn frame_submitted(&mut self) {
        for (chain, idx) in self.drawn.drain(..) {
            let Ok(fence) = (unsafe { self.gl.fence_sync(SYNC_GPU_COMMANDS_COMPLETE, 0) }) else {
                continue;
            };
            let mut st = chain.lock().unwrap();
            let old = std::mem::replace(&mut st.release[idx], fence_ptr(fence));
            if old != 0 {
                unsafe { self.gl.delete_sync(fence_of(old)) };
            }
        }
        // The app thread waits on these fences: they must reach the GPU even when no swap
        // follows.
        unsafe { self.gl.flush() };
    }
}

fn borrow(gr: &mut gpu::DirectContext, tex: u32, size: (i32, i32), alpha: bool) -> Option<Image> {
    let backend = unsafe {
        gpu::backend_textures::make_gl(
            size,
            gpu::Mipmapped::No,
            gpu::gl::TextureInfo {
                target: TEXTURE_2D,
                id: tex,
                format: RGBA8,
                protected: gpu::Protected::No,
            },
            "webgl",
        )
    };
    // GL rows go bottom up. Without `alpha` the drawing buffer is opaque, as in WebGL.
    let (ct, at) = if alpha {
        (ColorType::RGBA8888, AlphaType::Premul)
    } else {
        (ColorType::RGB888x, AlphaType::Opaque)
    };
    gpu::images::borrow_texture_from(gr, &backend, gpu::SurfaceOrigin::BottomLeft, ct, at, None)
}

// ---------------------------------------------------------------------------------------------
// The app thread's side: the contexts.

struct Fb {
    draw: u32,
    color: u32,
    depth: u32,
    resolve: u32,
    size: (i32, i32),
}

struct Ctx {
    id: u32,
    gl: glow::Context,
    context: PossiblyCurrentContext,
    chain: Arc<Mutex<Chain>>,
    fb: RefCell<Fb>,
    samples: i32,
    depth: bool,
    stencil: bool,
    /// WebGL pixel storage parameters that GL does not have.
    flip_y: RefCell<bool>,
    premultiply: RefCell<bool>,
    unpack_alignment: RefCell<i32>,
    /// OpenGL ES (else desktop GL).
    gles: bool,
    /// Live objects of the share group (kind → names) and fences, deleted with the context:
    /// the render context keeps the share group alive.
    objects: RefCell<HashMap<u32, HashSet<u32>>>,
    syncs: RefCell<HashSet<usize>>,
}

thread_local! {
    static CTXS: RefCell<HashMap<u32, Rc<Ctx>>> = RefCell::new(HashMap::new());
    static CURRENT: RefCell<Option<Rc<Ctx>>> = const { RefCell::new(None) };
}
static NEXT_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

fn err(msg: impl std::fmt::Display) -> Error {
    Error::from_reason(msg.to_string())
}

fn cur() -> Result<Rc<Ctx>> {
    CURRENT.with(|c| {
        c.borrow()
            .clone()
            .ok_or_else(|| err("no current WebGL context"))
    })
}

/// Run `f` with the current context's GL functions.
fn with_gl<T>(f: impl FnOnce(&glow::Context) -> T) -> Result<T> {
    let c = cur()?;
    Ok(f(&c.gl))
}

fn make_current(context: &PossiblyCurrentContext) -> std::result::Result<(), String> {
    match context {
        #[cfg(any(target_os = "linux", target_os = "android", target_os = "windows"))]
        PossiblyCurrentContext::Egl(c) => c.make_current_surfaceless().map_err(|e| e.to_string()),
        #[cfg(target_os = "linux")]
        PossiblyCurrentContext::Glx(c) => c.make_current_surfaceless().map_err(|e| e.to_string()),
        #[cfg(target_os = "windows")]
        PossiblyCurrentContext::Wgl(c) => c.make_current_surfaceless().or_else(|_| {
            use glutin::context::PossiblyCurrentGlContext;
            DC.with(|dc| match &*dc.borrow() {
                Some((_, surface)) => context.make_current(surface).map_err(|e| e.to_string()),
                None => Err("no device context for WGL".into()),
            })
        }),
        #[cfg(target_os = "macos")]
        PossiblyCurrentContext::Cgl(c) => c.make_current_surfaceless().map_err(|e| e.to_string()),
        #[allow(unreachable_patterns)]
        _ => Err("WebGL needs a surfaceless GL context".into()),
    }
}

fn current_from(nc: NotCurrentContext) -> std::result::Result<PossiblyCurrentContext, String> {
    use glutin::context::NotCurrentGlContext;
    let context = nc.treat_as_possibly_current();
    make_current(&context)?;
    Ok(context)
}

#[cfg(windows)]
thread_local! {
    /// WGL: many drivers make a context current only with a device context, never with none
    /// (`wglMakeCurrent(NULL, context)`). WebGL draws into its own framebuffers, so the
    /// window's DC serves only to make its contexts current on this thread. Keyed by the
    /// window, as the render thread can make a new one.
    static DC: RefCell<Option<(RawWindowHandle, glutin::surface::Surface<glutin::surface::WindowSurface>)>> =
        const { RefCell::new(None) };
}

/// Windows: the device context of `share`'s window for this thread (see `DC`).
#[cfg(windows)]
fn ensure_dc(share: &ShareRoot) -> Result<()> {
    use glutin::surface::{SurfaceAttributesBuilder, WindowSurface};
    DC.with(|dc| {
        if matches!(&*dc.borrow(), Some((w, _)) if *w == share.window) {
            return Ok(());
        }
        let one = NonZeroU32::MIN;
        let attrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(share.window, one, one);
        let surface =
            unsafe { share.display.create_window_surface(&share.config, &attrs) }.map_err(err)?;
        *dc.borrow_mut() = Some((share.window, surface));
        Ok(())
    })
}

fn nz(id: u32) -> Option<NonZeroU32> {
    NonZeroU32::new(id)
}

/// The clear values, write masks and the tests a clear depends on.
struct ClearState {
    color: [f32; 4],
    depth: f32,
    stencil: i32,
    color_mask: [i32; 4],
    depth_mask: bool,
    stencil_mask: [i32; 2],
    scissor: bool,
    discard: bool,
}

impl ClearState {
    unsafe fn save(gl: &glow::Context) -> Self {
        let mut color = [0f32; 4];
        gl.get_parameter_f32_slice(0x0C22, &mut color); // COLOR_CLEAR_VALUE
        let mut color_mask = [0i32; 4];
        gl.get_parameter_i32_slice(0x0C23, &mut color_mask); // COLOR_WRITEMASK
        ClearState {
            color,
            depth: gl.get_parameter_f32(0x0B73), // DEPTH_CLEAR_VALUE
            stencil: gl.get_parameter_i32(0x0B91), // STENCIL_CLEAR_VALUE
            color_mask,
            depth_mask: gl.get_parameter_i32(0x0B72) != 0, // DEPTH_WRITEMASK
            // STENCIL_WRITEMASK, STENCIL_BACK_WRITEMASK
            stencil_mask: [gl.get_parameter_i32(0x0B98), gl.get_parameter_i32(0x8CA5)],
            scissor: gl.is_enabled(SCISSOR_TEST),
            discard: gl.is_enabled(RASTERIZER_DISCARD),
        }
    }

    unsafe fn restore(&self, gl: &glow::Context) {
        let [r, g, b, a] = self.color;
        gl.clear_color(r, g, b, a);
        gl.clear_depth_f32(self.depth);
        gl.clear_stencil(self.stencil);
        let [mr, mg, mb, ma] = self.color_mask.map(|m| m != 0);
        gl.color_mask(mr, mg, mb, ma);
        gl.depth_mask(self.depth_mask);
        gl.stencil_mask_separate(0x0404, self.stencil_mask[0] as u32); // FRONT
        gl.stencil_mask_separate(0x0405, self.stencil_mask[1] as u32); // BACK
        if self.scissor {
            gl.enable(SCISSOR_TEST);
        }
        if self.discard {
            gl.enable(RASTERIZER_DISCARD);
        }
    }
}

impl Ctx {
    /// Make the drawing buffer `w`×`h`: the framebuffer and the swap chain. Keeps the bindings.
    fn alloc(&self, w: i32, h: i32) {
        let gl = &self.gl;
        let (w, h) = (w.max(1), h.max(1));
        unsafe {
            let fb_prev = gl.get_parameter_i32(FRAMEBUFFER_BINDING) as u32;
            let read_prev = gl.get_parameter_i32(READ_FRAMEBUFFER_BINDING) as u32;
            let rb_prev = gl.get_parameter_i32(RENDERBUFFER_BINDING) as u32;
            let unit_prev = gl.get_parameter_i32(ACTIVE_TEXTURE) as u32;
            gl.active_texture(0x84C0); // TEXTURE0
            let tex_prev = gl.get_parameter_i32(TEXTURE_BINDING_2D) as u32;

            let mut fb = self.fb.borrow_mut();
            for rb in [fb.color, fb.depth] {
                if let Some(rb) = nz(rb) {
                    gl.delete_renderbuffer(glow::NativeRenderbuffer(rb));
                }
            }
            if fb.draw == 0 {
                fb.draw = gl.create_framebuffer().map(|f| f.0.get()).unwrap_or(0);
                fb.resolve = gl.create_framebuffer().map(|f| f.0.get()).unwrap_or(0);
            }
            let draw = nz(fb.draw).map(glow::NativeFramebuffer);
            gl.bind_framebuffer(FRAMEBUFFER, draw);
            let color = gl.create_renderbuffer().ok();
            gl.bind_renderbuffer(RENDERBUFFER, color);
            if self.samples > 0 {
                gl.renderbuffer_storage_multisample(RENDERBUFFER, self.samples, RGBA8, w, h);
            } else {
                gl.renderbuffer_storage(RENDERBUFFER, RGBA8, w, h);
            }
            gl.framebuffer_renderbuffer(FRAMEBUFFER, COLOR_ATTACHMENT0, RENDERBUFFER, color);
            fb.color = color.map(|c| c.0.get()).unwrap_or(0);
            fb.depth = 0;
            if self.depth || self.stencil {
                let (format, attachment) = match (self.depth, self.stencil) {
                    (_, true) => (0x88F0, DEPTH_STENCIL_ATTACHMENT), // DEPTH24_STENCIL8
                    _ => (0x81A6, DEPTH_ATTACHMENT),                 // DEPTH_COMPONENT24
                };
                let ds = gl.create_renderbuffer().ok();
                gl.bind_renderbuffer(RENDERBUFFER, ds);
                if self.samples > 0 {
                    gl.renderbuffer_storage_multisample(RENDERBUFFER, self.samples, format, w, h);
                } else {
                    gl.renderbuffer_storage(RENDERBUFFER, format, w, h);
                }
                gl.framebuffer_renderbuffer(FRAMEBUFFER, attachment, RENDERBUFFER, ds);
                fb.depth = ds.map(|c| c.0.get()).unwrap_or(0);
            }
            // The WebGL drawing buffer starts cleared. The clear state is the app's (three caches
            // it), so it is put back.
            let saved = ClearState::save(gl);
            gl.disable(SCISSOR_TEST);
            gl.disable(RASTERIZER_DISCARD);
            gl.color_mask(true, true, true, true);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear_depth_f32(1.0);
            gl.depth_mask(true);
            gl.clear_stencil(0);
            gl.stencil_mask(0xffff_ffff);
            gl.clear(0x4000 | 0x100 | 0x400);
            saved.restore(gl);

            let mut st = self.chain.lock().unwrap();
            let old = st.tex;
            st.retired.extend(old.iter().copied().filter(|t| *t != 0));
            for slot in st.tex.iter_mut() {
                let t = gl.create_texture().ok();
                gl.bind_texture(TEXTURE_2D, t);
                gl.tex_parameter_i32(TEXTURE_2D, 0x2801, LINEAR); // MIN_FILTER
                gl.tex_parameter_i32(TEXTURE_2D, 0x2800, LINEAR); // MAG_FILTER
                gl.tex_parameter_i32(TEXTURE_2D, 0x2802, CLAMP_TO_EDGE);
                gl.tex_parameter_i32(TEXTURE_2D, 0x2803, CLAMP_TO_EDGE);
                gl.tex_storage_2d(TEXTURE_2D, 1, RGBA8, w, h);
                *slot = t.map(|t| t.0.get()).unwrap_or(0);
            }
            st.gen += 1;
            st.size = (w, h);
            st.front = None;
            fb.size = (w, h);

            gl.bind_texture(TEXTURE_2D, nz(tex_prev).map(glow::NativeTexture));
            gl.active_texture(unit_prev);
            gl.bind_renderbuffer(RENDERBUFFER, nz(rb_prev).map(glow::NativeRenderbuffer));
            let prev = |id: u32| {
                if id == 0 {
                    draw
                } else {
                    nz(id).map(glow::NativeFramebuffer)
                }
            };
            gl.bind_framebuffer(DRAW_FRAMEBUFFER, prev(fb_prev));
            gl.bind_framebuffer(READ_FRAMEBUFFER, prev(read_prev));
        }
    }

    /// The framebuffer to bind for a WebGL id: 0 (null) is the drawing buffer.
    fn fb_of(&self, id: u32) -> Option<glow::NativeFramebuffer> {
        let id = if id == 0 { self.fb.borrow().draw } else { id };
        nz(id).map(glow::NativeFramebuffer)
    }

    fn bound_is_default(&self, target: u32) -> bool {
        let pname = if target == READ_FRAMEBUFFER {
            READ_FRAMEBUFFER_BINDING
        } else {
            FRAMEBUFFER_BINDING
        };
        let id = unsafe { self.gl.get_parameter_i32(pname) } as u32;
        id == self.fb.borrow().draw
    }
}

/// The options of a new context (WebGL context attributes and the drawing buffer size).
#[napi(object)]
pub struct GlContextOptions {
    pub width: u32,
    pub height: u32,
    pub antialias: Option<bool>,
    pub alpha: Option<bool>,
    pub depth: Option<bool>,
    pub stencil: Option<bool>,
}

/// Make a WebGL context on this thread. None while the render thread has no GL context yet
/// (no window, or the offscreen backend, which has no GL).
#[napi]
pub fn gl_create(options: GlContextOptions) -> Result<Option<u32>> {
    let guard = SHARE.lock().unwrap();
    let Some(share) = guard.as_ref() else {
        return Ok(None);
    };
    let attrs = ContextAttributesBuilder::new()
        .with_context_api(share.api)
        .with_sharing(&RawShare(share.raw))
        .build(None);
    let nc = unsafe { share.display.create_context(&share.config, &attrs) }.map_err(err)?;
    #[cfg(windows)]
    ensure_dc(share)?;
    let context = current_from(nc).map_err(err)?;
    let display = share.display.clone();
    let gl =
        unsafe { glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name)) };
    let gles = matches!(share.api, ContextApi::Gles(_));
    drop(guard);
    unsafe {
        // WebGL 2 behaviour that GL leaves to the application.
        gl.enable(0x8D69); // PRIMITIVE_RESTART_FIXED_INDEX
        if !gles {
            gl.enable(0x8642); // PROGRAM_POINT_SIZE
            gl.enable(0x884F); // TEXTURE_CUBE_MAP_SEAMLESS
        }
    }
    let max_samples = unsafe { gl.get_parameter_i32(MAX_SAMPLES) };
    let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let chain = Arc::new(Mutex::new(Chain {
        alpha: options.alpha.unwrap_or(true),
        ..Default::default()
    }));
    chains(|c| c.insert(id, chain.clone()));
    let ctx = Rc::new(Ctx {
        id,
        gl,
        context,
        chain,
        fb: RefCell::new(Fb {
            draw: 0,
            color: 0,
            depth: 0,
            resolve: 0,
            size: (0, 0),
        }),
        samples: if options.antialias.unwrap_or(true) {
            max_samples.min(4)
        } else {
            0
        },
        depth: options.depth.unwrap_or(true),
        stencil: options.stencil.unwrap_or(false),
        flip_y: RefCell::new(false),
        premultiply: RefCell::new(false),
        unpack_alignment: RefCell::new(4),
        gles,
        objects: RefCell::new(HashMap::new()),
        syncs: RefCell::new(HashSet::new()),
    });
    ctx.alloc(options.width as i32, options.height as i32);
    unsafe {
        let draw = ctx.fb_of(0);
        ctx.gl.bind_framebuffer(FRAMEBUFFER, draw);
        ctx.gl
            .viewport(0, 0, options.width as i32, options.height as i32);
        ctx.gl
            .scissor(0, 0, options.width as i32, options.height as i32);
    }
    CTXS.with(|m| m.borrow_mut().insert(id, ctx.clone()));
    CURRENT.with(|c| *c.borrow_mut() = Some(ctx));
    Ok(Some(id))
}

/// Make the context current on this thread (the JS side calls it when it switches contexts).
#[napi]
pub fn gl_make_current(id: u32) -> Result<()> {
    let ctx = CTXS
        .with(|m| m.borrow().get(&id).cloned())
        .ok_or_else(|| err("no such WebGL context"))?;
    make_current(&ctx.context).map_err(err)?;
    CURRENT.with(|c| *c.borrow_mut() = Some(ctx));
    Ok(())
}

/// The drawing buffer size of the current context.
#[napi]
pub fn gl_resize(width: u32, height: u32) -> Result<()> {
    let c = cur()?;
    if c.fb.borrow().size != (width as i32, height as i32) {
        c.alloc(width as i32, height as i32);
    }
    Ok(())
}

/// expo-gl `endFrameEXP()`: hand the drawing buffer to the render thread.
#[napi]
pub fn gl_end_frame() -> Result<()> {
    let c = cur()?;
    let gl = &c.gl;
    let fb = c.fb.borrow();
    let (w, h) = fb.size;
    let idx = {
        let mut st = c.chain.lock().unwrap();
        let idx = (0..CHAIN)
            .find(|i| Some(*i) != st.front && Some(*i) != st.sampled)
            .unwrap_or(0);
        let release = std::mem::take(&mut st.release[idx]);
        if release != 0 {
            unsafe {
                gl.wait_sync(fence_of(release), 0, TIMEOUT_IGNORED);
                gl.delete_sync(fence_of(release));
            }
        }
        // A frame the render thread never took: its texture is free again.
        if st.front_fence != 0 {
            unsafe { gl.delete_sync(fence_of(std::mem::take(&mut st.front_fence))) };
        }
        let tex = st.tex[idx];
        drop(st);
        unsafe {
            let draw_prev = gl.get_parameter_i32(FRAMEBUFFER_BINDING) as u32;
            let read_prev = gl.get_parameter_i32(READ_FRAMEBUFFER_BINDING) as u32;
            let scissor = gl.is_enabled(SCISSOR_TEST);
            let discard = gl.is_enabled(RASTERIZER_DISCARD);
            gl.disable(SCISSOR_TEST);
            gl.disable(RASTERIZER_DISCARD);
            gl.bind_framebuffer(READ_FRAMEBUFFER, nz(fb.draw).map(glow::NativeFramebuffer));
            gl.bind_framebuffer(
                DRAW_FRAMEBUFFER,
                nz(fb.resolve).map(glow::NativeFramebuffer),
            );
            gl.framebuffer_texture_2d(
                DRAW_FRAMEBUFFER,
                COLOR_ATTACHMENT0,
                TEXTURE_2D,
                nz(tex).map(glow::NativeTexture),
                0,
            );
            gl.read_buffer(COLOR_ATTACHMENT0);
            gl.draw_buffers(&[COLOR_ATTACHMENT0]);
            gl.blit_framebuffer(0, 0, w, h, 0, 0, w, h, COLOR_BUFFER_BIT, NEAREST);
            if scissor {
                gl.enable(SCISSOR_TEST);
            }
            if discard {
                gl.enable(RASTERIZER_DISCARD);
            }
            gl.bind_framebuffer(DRAW_FRAMEBUFFER, nz(draw_prev).map(glow::NativeFramebuffer));
            gl.bind_framebuffer(READ_FRAMEBUFFER, nz(read_prev).map(glow::NativeFramebuffer));
        }
        idx
    };
    let fence = unsafe { gl.fence_sync(SYNC_GPU_COMMANDS_COMPLETE, 0) }.map_err(err)?;
    unsafe { gl.flush() };
    {
        let mut st = c.chain.lock().unwrap();
        st.front = Some(idx);
        st.front_fence = fence_ptr(fence);
    }
    let _ = crate::send(crate::render::Msg::GlFrame);
    Ok(())
}

/// Destroy a context. Its textures go to the render thread, which deletes them.
#[napi]
pub fn gl_destroy(id: u32) -> Result<()> {
    let Some(ctx) = CTXS.with(|m| m.borrow_mut().remove(&id)) else {
        return Ok(());
    };
    // The objects go with the context that owns them; the current context stays current.
    let previous = CURRENT.with(|c| c.borrow().clone()).filter(|c| c.id != id);
    make_current(&ctx.context).map_err(err)?;
    unsafe {
        let gl = &ctx.gl;
        let fb = ctx.fb.borrow();
        for f in [fb.draw, fb.resolve] {
            if let Some(f) = nz(f) {
                gl.delete_framebuffer(glow::NativeFramebuffer(f));
            }
        }
        for r in [fb.color, fb.depth] {
            if let Some(r) = nz(r) {
                gl.delete_renderbuffer(glow::NativeRenderbuffer(r));
            }
        }
        for (kind, names) in ctx.objects.borrow_mut().drain() {
            for name in names {
                delete_object(gl, kind, name);
            }
        }
        for sync in ctx.syncs.borrow_mut().drain() {
            gl.delete_sync(fence_of(sync));
        }
        gl.flush();
    }
    ctx.chain.lock().unwrap().destroyed = true;
    drop(ctx);
    if let Some(p) = &previous {
        make_current(&p.context).map_err(err)?;
    }
    CURRENT.with(|c| *c.borrow_mut() = previous);
    let _ = crate::send(crate::render::Msg::GlFrame);
    Ok(())
}

/// The `alpha` context attribute, which three gives when it asks the canvas for the context.
/// Without it the frames draw opaque.
#[napi]
pub fn gl_set_alpha(alpha: bool) -> Result<()> {
    let c = cur()?;
    let mut st = c.chain.lock().unwrap();
    if st.alpha != alpha {
        st.alpha = alpha;
        // The render thread makes its images again.
        st.gen += 1;
    }
    Ok(())
}

/// The id of the drawing buffer's framebuffer (getParameter gives it for the WebGL null).
#[napi]
pub fn gl_default_framebuffer() -> Result<u32> {
    Ok(cur()?.fb.borrow().draw)
}

/// Drawing buffer width and height.
#[napi]
pub fn gl_drawing_buffer_size() -> Result<Vec<i32>> {
    let (w, h) = cur()?.fb.borrow().size;
    Ok(vec![w, h])
}

/// True when the context is OpenGL ES (shaders go to GL unchanged); false for desktop GL.
#[napi]
pub fn gl_is_gles() -> Result<bool> {
    Ok(cur()?.gles)
}

// ---------------------------------------------------------------------------------------------
// Objects. Kinds: 1 buffer, 2 texture, 3 framebuffer, 4 renderbuffer, 5 vertex array,
// 6 sampler, 7 query, 8 transform feedback, 9 program.

/// Kinds whose objects live in the share group (not in one context): deleted with the context.
fn shared_kind(kind: u32) -> bool {
    matches!(kind, 1 | 2 | 4 | 6 | 9 | 10)
}

fn track(c: &Ctx, kind: u32, name: u32, live: bool) {
    if name == 0 || !shared_kind(kind) {
        return;
    }
    let mut objects = c.objects.borrow_mut();
    let set = objects.entry(kind).or_default();
    if live {
        set.insert(name);
    } else {
        set.remove(&name);
    }
}

unsafe fn delete_object(gl: &glow::Context, kind: u32, name: u32) {
    let Some(n) = nz(name) else { return };
    match kind {
        1 => gl.delete_buffer(glow::NativeBuffer(n)),
        2 => gl.delete_texture(glow::NativeTexture(n)),
        3 => gl.delete_framebuffer(glow::NativeFramebuffer(n)),
        4 => gl.delete_renderbuffer(glow::NativeRenderbuffer(n)),
        5 => gl.delete_vertex_array(glow::NativeVertexArray(n)),
        6 => gl.delete_sampler(glow::NativeSampler(n)),
        7 => gl.delete_query(glow::NativeQuery(n)),
        8 => gl.delete_transform_feedback(glow::NativeTransformFeedback(n)),
        9 => gl.delete_program(glow::NativeProgram(n)),
        10 => gl.delete_shader(glow::NativeShader(n)),
        _ => {}
    }
}

#[napi]
pub fn gl_create_object(kind: u32) -> Result<u32> {
    let c = cur()?;
    let name = create_object(&c.gl, kind);
    track(&c, kind, name, true);
    Ok(name)
}

fn create_object(gl: &glow::Context, kind: u32) -> u32 {
    unsafe {
        let id = match kind {
            1 => gl.create_buffer().map(|o| o.0),
            2 => gl.create_texture().map(|o| o.0),
            3 => gl.create_framebuffer().map(|o| o.0),
            4 => gl.create_renderbuffer().map(|o| o.0),
            5 => gl.create_vertex_array().map(|o| o.0),
            6 => gl.create_sampler().map(|o| o.0),
            7 => gl.create_query().map(|o| o.0),
            8 => gl.create_transform_feedback().map(|o| o.0),
            9 => gl.create_program().map(|o| o.0),
            _ => Err("unknown object kind".into()),
        };
        id.map(|i| i.get()).unwrap_or(0)
    }
}

#[napi]
pub fn gl_delete_object(kind: u32, id: u32) -> Result<()> {
    let c = cur()?;
    unsafe { delete_object(&c.gl, kind, id) };
    track(&c, kind, id, false);
    Ok(())
}

#[napi]
pub fn gl_is_object(kind: u32, id: u32) -> Result<bool> {
    let Some(n) = nz(id) else { return Ok(false) };
    with_gl(|gl| unsafe {
        match kind {
            1 => gl.is_buffer(glow::NativeBuffer(n)),
            2 => gl.is_texture(glow::NativeTexture(n)),
            3 => gl.is_framebuffer(glow::NativeFramebuffer(n)),
            4 => gl.is_renderbuffer(glow::NativeRenderbuffer(n)),
            8 => gl.is_transform_feedback(glow::NativeTransformFeedback(n)),
            9 => gl.is_program(glow::NativeProgram(n)),
            10 => gl.is_shader(glow::NativeShader(n)),
            _ => false,
        }
    })
}

#[napi]
pub fn gl_create_shader(kind: u32) -> Result<u32> {
    let c = cur()?;
    let name = unsafe { c.gl.create_shader(kind).map(|s| s.0.get()).unwrap_or(0) };
    track(&c, 10, name, true);
    Ok(name)
}

// ---------------------------------------------------------------------------------------------
// Bindings.

#[napi]
pub fn gl_bind_buffer(target: u32, id: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.bind_buffer(target, nz(id).map(glow::NativeBuffer)) })
}

#[napi]
pub fn gl_bind_buffer_base(target: u32, index: u32, id: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.bind_buffer_base(target, index, nz(id).map(glow::NativeBuffer)) })
}

#[napi]
pub fn gl_bind_buffer_range(
    target: u32,
    index: u32,
    id: u32,
    offset: i32,
    size: i32,
) -> Result<()> {
    with_gl(|gl| unsafe {
        gl.bind_buffer_range(target, index, nz(id).map(glow::NativeBuffer), offset, size)
    })
}

#[napi]
pub fn gl_bind_texture(target: u32, id: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.bind_texture(target, nz(id).map(glow::NativeTexture)) })
}

#[napi]
pub fn gl_bind_framebuffer(target: u32, id: u32) -> Result<()> {
    let c = cur()?;
    unsafe { c.gl.bind_framebuffer(target, c.fb_of(id)) };
    Ok(())
}

#[napi]
pub fn gl_bind_renderbuffer(target: u32, id: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.bind_renderbuffer(target, nz(id).map(glow::NativeRenderbuffer)) })
}

#[napi]
pub fn gl_bind_vertex_array(id: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.bind_vertex_array(nz(id).map(glow::NativeVertexArray)) })
}

#[napi]
pub fn gl_bind_sampler(unit: u32, id: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.bind_sampler(unit, nz(id).map(glow::NativeSampler)) })
}

#[napi]
pub fn gl_bind_transform_feedback(target: u32, id: u32) -> Result<()> {
    with_gl(|gl| unsafe {
        gl.bind_transform_feedback(target, nz(id).map(glow::NativeTransformFeedback))
    })
}

#[napi]
pub fn gl_use_program(id: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.use_program(nz(id).map(glow::NativeProgram)) })
}

#[napi]
pub fn gl_active_texture(unit: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.active_texture(unit) })
}

// ---------------------------------------------------------------------------------------------
// State.

#[napi]
pub fn gl_enable(cap: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.enable(cap) })
}

#[napi]
pub fn gl_disable(cap: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.disable(cap) })
}

#[napi]
pub fn gl_is_enabled(cap: u32) -> Result<bool> {
    with_gl(|gl| unsafe { gl.is_enabled(cap) })
}

#[napi]
pub fn gl_viewport(x: i32, y: i32, w: i32, h: i32) -> Result<()> {
    with_gl(|gl| unsafe { gl.viewport(x, y, w, h) })
}

#[napi]
pub fn gl_scissor(x: i32, y: i32, w: i32, h: i32) -> Result<()> {
    with_gl(|gl| unsafe { gl.scissor(x, y, w, h) })
}

#[napi]
pub fn gl_clear_color(r: f64, g: f64, b: f64, a: f64) -> Result<()> {
    with_gl(|gl| unsafe { gl.clear_color(r as f32, g as f32, b as f32, a as f32) })
}

#[napi]
pub fn gl_clear_depth(d: f64) -> Result<()> {
    with_gl(|gl| unsafe { gl.clear_depth_f32(d as f32) })
}

#[napi]
pub fn gl_clear_stencil(s: i32) -> Result<()> {
    with_gl(|gl| unsafe { gl.clear_stencil(s) })
}

#[napi]
pub fn gl_clear(mask: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.clear(mask) })
}

#[napi]
pub fn gl_color_mask(r: bool, g: bool, b: bool, a: bool) -> Result<()> {
    with_gl(|gl| unsafe { gl.color_mask(r, g, b, a) })
}

#[napi]
pub fn gl_depth_mask(flag: bool) -> Result<()> {
    with_gl(|gl| unsafe { gl.depth_mask(flag) })
}

#[napi]
pub fn gl_depth_func(func: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.depth_func(func) })
}

#[napi]
pub fn gl_depth_range(near: f64, far: f64) -> Result<()> {
    with_gl(|gl| unsafe { gl.depth_range_f32(near as f32, far as f32) })
}

#[napi]
pub fn gl_stencil_func_separate(face: u32, func: u32, reference: i32, mask: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.stencil_func_separate(face, func, reference, mask) })
}

#[napi]
pub fn gl_stencil_mask_separate(face: u32, mask: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.stencil_mask_separate(face, mask) })
}

#[napi]
pub fn gl_stencil_op_separate(face: u32, fail: u32, zfail: u32, zpass: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.stencil_op_separate(face, fail, zfail, zpass) })
}

#[napi]
pub fn gl_blend_color(r: f64, g: f64, b: f64, a: f64) -> Result<()> {
    with_gl(|gl| unsafe { gl.blend_color(r as f32, g as f32, b as f32, a as f32) })
}

#[napi]
pub fn gl_blend_equation_separate(rgb: u32, alpha: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.blend_equation_separate(rgb, alpha) })
}

#[napi]
pub fn gl_blend_func_separate(src_rgb: u32, dst_rgb: u32, src_a: u32, dst_a: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.blend_func_separate(src_rgb, dst_rgb, src_a, dst_a) })
}

#[napi]
pub fn gl_cull_face(mode: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.cull_face(mode) })
}

#[napi]
pub fn gl_front_face(mode: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.front_face(mode) })
}

#[napi]
pub fn gl_line_width(w: f64) -> Result<()> {
    with_gl(|gl| unsafe { gl.line_width(w as f32) })
}

#[napi]
pub fn gl_polygon_offset(factor: f64, units: f64) -> Result<()> {
    with_gl(|gl| unsafe { gl.polygon_offset(factor as f32, units as f32) })
}

#[napi]
pub fn gl_sample_coverage(value: f64, invert: bool) -> Result<()> {
    with_gl(|gl| unsafe { gl.sample_coverage(value as f32, invert) })
}

#[napi]
pub fn gl_hint(target: u32, mode: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.hint(target, mode) })
}

#[napi]
pub fn gl_pixel_storei(pname: u32, value: i32) -> Result<()> {
    let c = cur()?;
    match pname {
        UNPACK_FLIP_Y_WEBGL => *c.flip_y.borrow_mut() = value != 0,
        UNPACK_PREMULTIPLY_ALPHA_WEBGL => *c.premultiply.borrow_mut() = value != 0,
        UNPACK_COLORSPACE_CONVERSION_WEBGL => {}
        _ => {
            if pname == UNPACK_ALIGNMENT {
                *c.unpack_alignment.borrow_mut() = value;
            }
            unsafe { c.gl.pixel_store_i32(pname, value) };
        }
    }
    Ok(())
}

#[napi]
pub fn gl_get_error() -> Result<u32> {
    with_gl(|gl| unsafe { gl.get_error() })
}

#[napi]
pub fn gl_flush() -> Result<()> {
    with_gl(|gl| unsafe { gl.flush() })
}

#[napi]
pub fn gl_finish() -> Result<()> {
    with_gl(|gl| unsafe { gl.finish() })
}

// ---------------------------------------------------------------------------------------------
// Queries of state. The JS side knows the type of each parameter.

#[napi]
pub fn gl_get_parameter_i(pname: u32, count: u32) -> Result<Vec<i32>> {
    let c = cur()?;
    // glGet writes as many values as the parameter has, whatever the caller expects.
    let mut v = vec![0i32; QUERY_ROOM.max(count as usize)];
    unsafe { c.gl.get_parameter_i32_slice(pname, &mut v) };
    v.truncate(count.max(1) as usize);
    Ok(v)
}

/// Room for the values of one glGet; the largest WebGL 2 parameters have 16.
const QUERY_ROOM: usize = 64;

#[napi]
pub fn gl_get_parameter_f(pname: u32, count: u32) -> Result<Vec<f64>> {
    let c = cur()?;
    let mut v = vec![0f32; QUERY_ROOM.max(count as usize)];
    unsafe { c.gl.get_parameter_f32_slice(pname, &mut v) };
    v.truncate(count.max(1) as usize);
    Ok(v.into_iter().map(f64::from).collect())
}

#[napi]
pub fn gl_get_parameter_indexed_i(pname: u32, index: u32) -> Result<i32> {
    with_gl(|gl| unsafe { gl.get_parameter_indexed_i32(pname, index) })
}

#[napi]
pub fn gl_get_parameter_string(pname: u32) -> Result<String> {
    with_gl(|gl| unsafe { gl.get_parameter_string(pname) })
}

/// GL extension names of the context.
#[napi]
pub fn gl_extensions() -> Result<Vec<String>> {
    with_gl(|gl| gl.supported_extensions().iter().cloned().collect())
}

#[napi]
pub fn gl_get_buffer_parameter(target: u32, pname: u32) -> Result<i32> {
    with_gl(|gl| unsafe { gl.get_buffer_parameter_i32(target, pname) })
}

#[napi]
pub fn gl_get_tex_parameter(target: u32, pname: u32) -> Result<f64> {
    with_gl(|gl| unsafe { gl.get_tex_parameter_f32(target, pname) as f64 })
}

#[napi]
pub fn gl_get_renderbuffer_parameter(target: u32, pname: u32) -> Result<i32> {
    with_gl(|gl| unsafe { gl.get_renderbuffer_parameter_i32(target, pname) })
}

#[napi]
pub fn gl_get_framebuffer_attachment_parameter(
    target: u32,
    attachment: u32,
    pname: u32,
) -> Result<i32> {
    let c = cur()?;
    let attachment = default_attachment(&c, target, attachment);
    Ok(unsafe {
        c.gl.get_framebuffer_attachment_parameter_i32(target, attachment, pname)
    })
}

#[napi]
pub fn gl_get_internalformat_parameter(
    target: u32,
    format: u32,
    pname: u32,
    count: u32,
) -> Result<Vec<i32>> {
    let c = cur()?;
    let mut v = vec![0i32; count.max(1) as usize];
    unsafe {
        c.gl.get_internal_format_i32_slice(target, format, pname, &mut v)
    };
    Ok(v)
}

#[napi]
pub fn gl_get_vertex_attrib(index: u32, pname: u32) -> Result<Vec<f64>> {
    let c = cur()?;
    let mut v = [0f32; 4];
    unsafe {
        c.gl.get_vertex_attrib_parameter_f32_slice(index, pname, &mut v)
    };
    Ok(v.into_iter().map(f64::from).collect())
}

#[napi]
pub fn gl_get_sampler_parameter(sampler: u32, pname: u32) -> Result<f64> {
    let Some(n) = nz(sampler) else { return Ok(0.0) };
    with_gl(|gl| unsafe { gl.get_sampler_parameter_f32(glow::NativeSampler(n), pname) as f64 })
}

#[napi]
pub fn gl_get_query_parameter(query: u32, pname: u32) -> Result<u32> {
    let Some(n) = nz(query) else { return Ok(0) };
    with_gl(|gl| unsafe { gl.get_query_parameter_u32(glow::NativeQuery(n), pname) })
}

/// The WebGL default framebuffer has BACK, DEPTH and STENCIL; ours has GL attachments.
fn default_attachment(c: &Ctx, target: u32, attachment: u32) -> u32 {
    if !c.bound_is_default(target) {
        return attachment;
    }
    match attachment {
        BACK | COLOR => COLOR_ATTACHMENT0,
        DEPTH => DEPTH_ATTACHMENT,
        STENCIL => STENCIL_ATTACHMENT,
        a => a,
    }
}

// ---------------------------------------------------------------------------------------------
// Buffers.

#[napi]
pub fn gl_buffer_data_size(target: u32, size: i32, usage: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.buffer_data_size(target, size, usage) })
}

#[napi]
pub fn gl_buffer_data(target: u32, data: &[u8], usage: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.buffer_data_u8_slice(target, data, usage) })
}

#[napi]
pub fn gl_buffer_sub_data(target: u32, offset: i32, data: &[u8]) -> Result<()> {
    with_gl(|gl| unsafe { gl.buffer_sub_data_u8_slice(target, offset, data) })
}

#[napi]
pub fn gl_copy_buffer_sub_data(
    read: u32,
    write: u32,
    read_offset: i32,
    write_offset: i32,
    size: i32,
) -> Result<()> {
    with_gl(|gl| unsafe { gl.copy_buffer_sub_data(read, write, read_offset, write_offset, size) })
}

#[napi]
pub fn gl_get_buffer_sub_data(target: u32, offset: i32, mut dst: Uint8Array) -> Result<()> {
    with_gl(|gl| unsafe { gl.get_buffer_sub_data(target, offset, dst.as_mut()) })
}

// ---------------------------------------------------------------------------------------------
// Vertex attributes and drawing.

#[napi]
pub fn gl_enable_vertex_attrib_array(index: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.enable_vertex_attrib_array(index) })
}

#[napi]
pub fn gl_disable_vertex_attrib_array(index: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.disable_vertex_attrib_array(index) })
}

/// WebGL has no client-side arrays: a vertex or index pointer is an offset into a bound buffer.
fn check_bound(c: &Ctx, binding: u32, what: &str) -> Result<()> {
    if unsafe { c.gl.get_parameter_i32(binding) } == 0 {
        return Err(err(format!("no {what} buffer is bound")));
    }
    Ok(())
}

#[napi]
pub fn gl_vertex_attrib_pointer(
    index: u32,
    size: i32,
    ty: u32,
    normalized: bool,
    stride: i32,
    offset: i32,
) -> Result<()> {
    let c = cur()?;
    check_bound(&c, 0x8894, "ARRAY_BUFFER")?; // ARRAY_BUFFER_BINDING
    unsafe {
        c.gl.vertex_attrib_pointer_f32(index, size, ty, normalized, stride, offset)
    };
    Ok(())
}

#[napi]
pub fn gl_vertex_attrib_i_pointer(
    index: u32,
    size: i32,
    ty: u32,
    stride: i32,
    offset: i32,
) -> Result<()> {
    let c = cur()?;
    check_bound(&c, 0x8894, "ARRAY_BUFFER")?; // ARRAY_BUFFER_BINDING
    unsafe {
        c.gl.vertex_attrib_pointer_i32(index, size, ty, stride, offset)
    };
    Ok(())
}

#[napi]
pub fn gl_vertex_attrib_divisor(index: u32, divisor: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.vertex_attrib_divisor(index, divisor) })
}

#[napi]
pub fn gl_vertex_attrib4f(index: u32, x: f64, y: f64, z: f64, w: f64) -> Result<()> {
    with_gl(|gl| unsafe { gl.vertex_attrib_4_f32(index, x as f32, y as f32, z as f32, w as f32) })
}

#[napi]
pub fn gl_vertex_attrib_i4i(index: u32, x: i32, y: i32, z: i32, w: i32) -> Result<()> {
    with_gl(|gl| unsafe { gl.vertex_attrib_4_i32(index, x, y, z, w) })
}

#[napi]
pub fn gl_vertex_attrib_i4ui(index: u32, x: u32, y: u32, z: u32, w: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.vertex_attrib_4_u32(index, x, y, z, w) })
}

#[napi]
pub fn gl_draw_arrays(mode: u32, first: i32, count: i32) -> Result<()> {
    with_gl(|gl| unsafe { gl.draw_arrays(mode, first, count) })
}

#[napi]
pub fn gl_draw_elements(mode: u32, count: i32, ty: u32, offset: i32) -> Result<()> {
    let c = cur()?;
    check_bound(&c, ELEMENT_ARRAY_BUFFER_BINDING, "ELEMENT_ARRAY_BUFFER")?;
    unsafe { c.gl.draw_elements(mode, count, ty, offset) };
    Ok(())
}

#[napi]
pub fn gl_draw_arrays_instanced(mode: u32, first: i32, count: i32, instances: i32) -> Result<()> {
    with_gl(|gl| unsafe { gl.draw_arrays_instanced(mode, first, count, instances) })
}

#[napi]
pub fn gl_draw_elements_instanced(
    mode: u32,
    count: i32,
    ty: u32,
    offset: i32,
    instances: i32,
) -> Result<()> {
    let c = cur()?;
    check_bound(&c, ELEMENT_ARRAY_BUFFER_BINDING, "ELEMENT_ARRAY_BUFFER")?;
    unsafe {
        c.gl.draw_elements_instanced(mode, count, ty, offset, instances)
    };
    Ok(())
}

#[napi]
pub fn gl_draw_range_elements(
    mode: u32,
    start: u32,
    end: u32,
    count: i32,
    ty: u32,
    offset: i32,
) -> Result<()> {
    // glow has no glDrawRangeElements; the range is only a hint.
    let _ = (start, end);
    gl_draw_elements(mode, count, ty, offset)
}

#[napi]
pub fn gl_draw_buffers(buffers: Vec<u32>) -> Result<()> {
    let c = cur()?;
    let default = c.bound_is_default(DRAW_FRAMEBUFFER);
    let mapped: Vec<u32> = buffers
        .into_iter()
        .map(|b| {
            if default && b == BACK {
                COLOR_ATTACHMENT0
            } else {
                b
            }
        })
        .collect();
    unsafe { c.gl.draw_buffers(&mapped) };
    Ok(())
}

#[napi]
pub fn gl_read_buffer(src: u32) -> Result<()> {
    let c = cur()?;
    let src = if src == BACK && c.bound_is_default(READ_FRAMEBUFFER) {
        COLOR_ATTACHMENT0
    } else {
        src
    };
    unsafe { c.gl.read_buffer(src) };
    Ok(())
}

/// clearBuffer reads 4 values for COLOR and 1 for DEPTH or STENCIL.
fn check_clear_values(buffer: u32, len: usize) -> Result<()> {
    let need = if buffer == COLOR { 4 } else { 1 };
    if len < need {
        return Err(err(format!("clearBuffer: {len} of {need} values")));
    }
    Ok(())
}

#[napi]
pub fn gl_clear_buffer_fv(buffer: u32, draw_buffer: u32, values: &[f32]) -> Result<()> {
    check_clear_values(buffer, values.len())?;
    with_gl(|gl| unsafe { gl.clear_buffer_f32_slice(buffer, draw_buffer, values) })
}

#[napi]
pub fn gl_clear_buffer_iv(buffer: u32, draw_buffer: u32, values: &[i32]) -> Result<()> {
    check_clear_values(buffer, values.len())?;
    with_gl(|gl| unsafe { gl.clear_buffer_i32_slice(buffer, draw_buffer, values) })
}

#[napi]
pub fn gl_clear_buffer_uiv(buffer: u32, draw_buffer: u32, values: &[u32]) -> Result<()> {
    check_clear_values(buffer, values.len())?;
    with_gl(|gl| unsafe { gl.clear_buffer_u32_slice(buffer, draw_buffer, values) })
}

#[napi]
pub fn gl_clear_buffer_fi(buffer: u32, draw_buffer: i32, depth: f64, stencil: i32) -> Result<()> {
    with_gl(|gl| unsafe {
        gl.clear_buffer_depth_stencil(buffer, draw_buffer as u32, depth as f32, stencil)
    })
}

// ---------------------------------------------------------------------------------------------
// Shaders and programs.

#[napi]
pub fn gl_shader_source(shader: u32, source: String) -> Result<()> {
    let Some(n) = nz(shader) else { return Ok(()) };
    with_gl(|gl| unsafe { gl.shader_source(glow::NativeShader(n), &source) })
}

#[napi]
pub fn gl_compile_shader(shader: u32) -> Result<()> {
    let Some(n) = nz(shader) else { return Ok(()) };
    with_gl(|gl| unsafe { gl.compile_shader(glow::NativeShader(n)) })
}

#[napi]
pub fn gl_get_shader_parameter(shader: u32, pname: u32) -> Result<i32> {
    let Some(n) = nz(shader) else { return Ok(0) };
    let c = cur()?;
    Ok(unsafe {
        let s = glow::NativeShader(n);
        match pname {
            0x8B81 => c.gl.get_shader_compile_status(s) as i32, // COMPILE_STATUS
            0x8B80 => 0,                                        // DELETE_STATUS
            0x8B4F => {
                // SHADER_TYPE: glow has no getter; the JS side keeps the type.
                0
            }
            _ => 0,
        }
    })
}

#[napi]
pub fn gl_get_shader_info_log(shader: u32) -> Result<String> {
    let Some(n) = nz(shader) else {
        return Ok(String::new());
    };
    with_gl(|gl| unsafe { gl.get_shader_info_log(glow::NativeShader(n)) })
}

#[napi]
pub fn gl_get_shader_precision_format(shader_type: u32, precision: u32) -> Result<Vec<i32>> {
    with_gl(|gl| unsafe {
        match gl.get_shader_precision_format(shader_type, precision) {
            Some(f) => vec![f.range_min, f.range_max, f.precision],
            // Desktop GL without ES2 compatibility: report IEEE single precision.
            None => vec![127, 127, 23],
        }
    })
}

#[napi]
pub fn gl_attach_shader(program: u32, shader: u32) -> Result<()> {
    let (Some(p), Some(s)) = (nz(program), nz(shader)) else {
        return Ok(());
    };
    with_gl(|gl| unsafe { gl.attach_shader(glow::NativeProgram(p), glow::NativeShader(s)) })
}

#[napi]
pub fn gl_detach_shader(program: u32, shader: u32) -> Result<()> {
    let (Some(p), Some(s)) = (nz(program), nz(shader)) else {
        return Ok(());
    };
    with_gl(|gl| unsafe { gl.detach_shader(glow::NativeProgram(p), glow::NativeShader(s)) })
}

#[napi]
pub fn gl_link_program(program: u32) -> Result<()> {
    let Some(p) = nz(program) else { return Ok(()) };
    with_gl(|gl| unsafe { gl.link_program(glow::NativeProgram(p)) })
}

#[napi]
pub fn gl_validate_program(program: u32) -> Result<()> {
    let Some(p) = nz(program) else { return Ok(()) };
    with_gl(|gl| unsafe { gl.validate_program(glow::NativeProgram(p)) })
}

#[napi]
pub fn gl_get_program_parameter(program: u32, pname: u32) -> Result<i32> {
    let Some(p) = nz(program) else { return Ok(0) };
    with_gl(|gl| unsafe { gl.get_program_parameter_i32(glow::NativeProgram(p), pname) })
}

#[napi]
pub fn gl_get_program_info_log(program: u32) -> Result<String> {
    let Some(p) = nz(program) else {
        return Ok(String::new());
    };
    with_gl(|gl| unsafe { gl.get_program_info_log(glow::NativeProgram(p)) })
}

#[napi]
pub fn gl_bind_attrib_location(program: u32, index: u32, name: String) -> Result<()> {
    let Some(p) = nz(program) else { return Ok(()) };
    with_gl(|gl| unsafe { gl.bind_attrib_location(glow::NativeProgram(p), index, &name) })
}

#[napi]
pub fn gl_get_attrib_location(program: u32, name: String) -> Result<i32> {
    let Some(p) = nz(program) else { return Ok(-1) };
    with_gl(|gl| unsafe {
        gl.get_attrib_location(glow::NativeProgram(p), &name)
            .map(|l| l as i32)
            .unwrap_or(-1)
    })
}

#[napi]
pub fn gl_get_frag_data_location(program: u32, name: String) -> Result<i32> {
    let Some(p) = nz(program) else { return Ok(-1) };
    with_gl(|gl| unsafe { gl.get_frag_data_location(glow::NativeProgram(p), &name) })
}

/// -1 when the uniform does not exist or is not active.
#[napi]
pub fn gl_get_uniform_location(program: u32, name: String) -> Result<i32> {
    let Some(p) = nz(program) else { return Ok(-1) };
    with_gl(|gl| unsafe {
        gl.get_uniform_location(glow::NativeProgram(p), &name)
            .map(|l| l.0 as i32)
            .unwrap_or(-1)
    })
}

#[napi(object)]
pub struct ActiveInfo {
    pub size: i32,
    pub r#type: u32,
    pub name: String,
}

#[napi]
pub fn gl_get_active_uniform(program: u32, index: u32) -> Result<Option<ActiveInfo>> {
    let Some(p) = nz(program) else {
        return Ok(None);
    };
    with_gl(|gl| unsafe {
        gl.get_active_uniform(glow::NativeProgram(p), index)
            .map(|u| ActiveInfo {
                size: u.size,
                r#type: u.utype,
                name: u.name,
            })
    })
}

#[napi]
pub fn gl_get_active_attrib(program: u32, index: u32) -> Result<Option<ActiveInfo>> {
    let Some(p) = nz(program) else {
        return Ok(None);
    };
    with_gl(|gl| unsafe {
        gl.get_active_attribute(glow::NativeProgram(p), index)
            .map(|u| ActiveInfo {
                size: u.size,
                r#type: u.atype,
                name: u.name,
            })
    })
}

#[napi]
pub fn gl_get_uniform_block_index(program: u32, name: String) -> Result<u32> {
    let Some(p) = nz(program) else {
        return Ok(u32::MAX);
    };
    with_gl(|gl| unsafe {
        gl.get_uniform_block_index(glow::NativeProgram(p), &name)
            .unwrap_or(u32::MAX)
    })
}

#[napi]
pub fn gl_uniform_block_binding(program: u32, index: u32, binding: u32) -> Result<()> {
    let Some(p) = nz(program) else { return Ok(()) };
    with_gl(|gl| unsafe { gl.uniform_block_binding(glow::NativeProgram(p), index, binding) })
}

#[napi]
pub fn gl_get_active_uniform_block_parameter(
    program: u32,
    index: u32,
    pname: u32,
    count: u32,
) -> Result<Vec<i32>> {
    let Some(p) = nz(program) else {
        return Ok(vec![]);
    };
    let c = cur()?;
    // UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES writes one value per active uniform of the block.
    let room = if pname == 0x8A43 {
        let n = unsafe {
            c.gl.get_active_uniform_block_parameter_i32(glow::NativeProgram(p), index, 0x8A42)
        };
        n.max(0) as usize
    } else {
        1
    };
    let mut v = vec![0i32; room.max(count as usize).max(1)];
    unsafe {
        c.gl.get_active_uniform_block_parameter_i32_slice(
            glow::NativeProgram(p),
            index,
            pname,
            &mut v,
        )
    };
    Ok(v)
}

#[napi]
pub fn gl_get_active_uniform_block_name(program: u32, index: u32) -> Result<String> {
    let Some(p) = nz(program) else {
        return Ok(String::new());
    };
    with_gl(|gl| unsafe { gl.get_active_uniform_block_name(glow::NativeProgram(p), index) })
}

#[napi]
pub fn gl_get_uniform_indices(program: u32, names: Vec<String>) -> Result<Vec<u32>> {
    let Some(p) = nz(program) else {
        return Ok(vec![]);
    };
    with_gl(|gl| unsafe {
        let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        gl.get_uniform_indices(glow::NativeProgram(p), &refs)
            .into_iter()
            .map(|i| i.unwrap_or(u32::MAX))
            .collect()
    })
}

#[napi]
pub fn gl_get_active_uniforms(program: u32, indices: Vec<u32>, pname: u32) -> Result<Vec<i32>> {
    let Some(p) = nz(program) else {
        return Ok(vec![]);
    };
    with_gl(|gl| unsafe {
        gl.get_active_uniforms_parameter(glow::NativeProgram(p), &indices, pname)
    })
}

#[napi]
pub fn gl_transform_feedback_varyings(
    program: u32,
    varyings: Vec<String>,
    mode: u32,
) -> Result<()> {
    let Some(p) = nz(program) else { return Ok(()) };
    with_gl(|gl| unsafe {
        let refs: Vec<&str> = varyings.iter().map(|s| s.as_str()).collect();
        gl.transform_feedback_varyings(glow::NativeProgram(p), &refs, mode)
    })
}

#[napi]
pub fn gl_begin_transform_feedback(mode: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.begin_transform_feedback(mode) })
}

#[napi]
pub fn gl_end_transform_feedback() -> Result<()> {
    with_gl(|gl| unsafe { gl.end_transform_feedback() })
}

// ---------------------------------------------------------------------------------------------
// Uniforms. `kind`: 1 float, 2 int, 3 uint; `n`: components (1 to 4).

fn loc(l: i32) -> Option<glow::NativeUniformLocation> {
    (l >= 0).then_some(glow::NativeUniformLocation(l as u32))
}

#[napi]
pub fn gl_uniformf(l: i32, n: u32, x: f64, y: f64, z: f64, w: f64) -> Result<()> {
    let l = loc(l);
    with_gl(|gl| unsafe {
        let (x, y, z, w) = (x as f32, y as f32, z as f32, w as f32);
        match n {
            1 => gl.uniform_1_f32(l.as_ref(), x),
            2 => gl.uniform_2_f32(l.as_ref(), x, y),
            3 => gl.uniform_3_f32(l.as_ref(), x, y, z),
            _ => gl.uniform_4_f32(l.as_ref(), x, y, z, w),
        }
    })
}

#[napi]
pub fn gl_uniformi(l: i32, n: u32, x: i32, y: i32, z: i32, w: i32) -> Result<()> {
    let l = loc(l);
    with_gl(|gl| unsafe {
        match n {
            1 => gl.uniform_1_i32(l.as_ref(), x),
            2 => gl.uniform_2_i32(l.as_ref(), x, y),
            3 => gl.uniform_3_i32(l.as_ref(), x, y, z),
            _ => gl.uniform_4_i32(l.as_ref(), x, y, z, w),
        }
    })
}

#[napi]
pub fn gl_uniformui(l: i32, n: u32, x: u32, y: u32, z: u32, w: u32) -> Result<()> {
    let l = loc(l);
    with_gl(|gl| unsafe {
        match n {
            1 => gl.uniform_1_u32(l.as_ref(), x),
            2 => gl.uniform_2_u32(l.as_ref(), x, y),
            3 => gl.uniform_3_u32(l.as_ref(), x, y, z),
            _ => gl.uniform_4_u32(l.as_ref(), x, y, z, w),
        }
    })
}

#[napi]
pub fn gl_uniformfv(l: i32, n: u32, v: &[f32]) -> Result<()> {
    let l = loc(l);
    with_gl(|gl| unsafe {
        match n {
            1 => gl.uniform_1_f32_slice(l.as_ref(), v),
            2 => gl.uniform_2_f32_slice(l.as_ref(), v),
            3 => gl.uniform_3_f32_slice(l.as_ref(), v),
            _ => gl.uniform_4_f32_slice(l.as_ref(), v),
        }
    })
}

#[napi]
pub fn gl_uniformiv(l: i32, n: u32, v: &[i32]) -> Result<()> {
    let l = loc(l);
    with_gl(|gl| unsafe {
        match n {
            1 => gl.uniform_1_i32_slice(l.as_ref(), v),
            2 => gl.uniform_2_i32_slice(l.as_ref(), v),
            3 => gl.uniform_3_i32_slice(l.as_ref(), v),
            _ => gl.uniform_4_i32_slice(l.as_ref(), v),
        }
    })
}

#[napi]
pub fn gl_uniformuiv(l: i32, n: u32, v: &[u32]) -> Result<()> {
    let l = loc(l);
    with_gl(|gl| unsafe {
        match n {
            1 => gl.uniform_1_u32_slice(l.as_ref(), v),
            2 => gl.uniform_2_u32_slice(l.as_ref(), v),
            3 => gl.uniform_3_u32_slice(l.as_ref(), v),
            _ => gl.uniform_4_u32_slice(l.as_ref(), v),
        }
    })
}

/// `cols`×`rows` float matrices (column major, as WebGL; `transpose` must be false there).
#[napi]
pub fn gl_uniform_matrixfv(l: i32, cols: u32, rows: u32, transpose: bool, v: &[f32]) -> Result<()> {
    let l = loc(l);
    let l = l.as_ref();
    with_gl(|gl| unsafe {
        match (cols, rows) {
            (2, 2) => gl.uniform_matrix_2_f32_slice(l, transpose, v),
            (3, 3) => gl.uniform_matrix_3_f32_slice(l, transpose, v),
            (4, 4) => gl.uniform_matrix_4_f32_slice(l, transpose, v),
            (2, 3) => gl.uniform_matrix_2x3_f32_slice(l, transpose, v),
            (2, 4) => gl.uniform_matrix_2x4_f32_slice(l, transpose, v),
            (3, 2) => gl.uniform_matrix_3x2_f32_slice(l, transpose, v),
            (3, 4) => gl.uniform_matrix_3x4_f32_slice(l, transpose, v),
            (4, 2) => gl.uniform_matrix_4x2_f32_slice(l, transpose, v),
            (4, 3) => gl.uniform_matrix_4x3_f32_slice(l, transpose, v),
            _ => {}
        }
    })
}

#[napi]
pub fn gl_get_uniform(program: u32, l: i32, kind: u32, count: u32) -> Result<Vec<f64>> {
    let (Some(p), Some(l)) = (nz(program), loc(l)) else {
        return Ok(vec![]);
    };
    let c = cur()?;
    // glGetUniform writes the whole element (up to a mat4), whatever the caller expects.
    let n = count.clamp(1, 16) as usize;
    let room = 16;
    let mut out: Vec<f64> = unsafe {
        let p = glow::NativeProgram(p);
        match kind {
            2 => {
                let mut v = vec![0i32; room];
                c.gl.get_uniform_i32(p, &l, &mut v);
                v.into_iter().map(f64::from).collect()
            }
            3 => {
                let mut v = vec![0u32; room];
                c.gl.get_uniform_u32(p, &l, &mut v);
                v.into_iter().map(f64::from).collect()
            }
            _ => {
                let mut v = vec![0f32; room];
                c.gl.get_uniform_f32(p, &l, &mut v);
                v.into_iter().map(f64::from).collect()
            }
        }
    };
    out.truncate(n);
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Textures, samplers, renderbuffers, framebuffers.

#[napi]
pub fn gl_tex_parameteri(target: u32, pname: u32, value: i32) -> Result<()> {
    with_gl(|gl| unsafe { gl.tex_parameter_i32(target, pname, value) })
}

#[napi]
pub fn gl_tex_parameterf(target: u32, pname: u32, value: f64) -> Result<()> {
    with_gl(|gl| unsafe { gl.tex_parameter_f32(target, pname, value as f32) })
}

#[napi]
pub fn gl_sampler_parameteri(sampler: u32, pname: u32, value: i32) -> Result<()> {
    let Some(n) = nz(sampler) else { return Ok(()) };
    with_gl(|gl| unsafe { gl.sampler_parameter_i32(glow::NativeSampler(n), pname, value) })
}

#[napi]
pub fn gl_sampler_parameterf(sampler: u32, pname: u32, value: f64) -> Result<()> {
    let Some(n) = nz(sampler) else { return Ok(()) };
    with_gl(|gl| unsafe { gl.sampler_parameter_f32(glow::NativeSampler(n), pname, value as f32) })
}

#[napi]
pub fn gl_generate_mipmap(target: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.generate_mipmap(target) })
}

#[napi]
pub fn gl_tex_storage2d(target: u32, levels: i32, format: u32, w: i32, h: i32) -> Result<()> {
    with_gl(|gl| unsafe { gl.tex_storage_2d(target, levels, format, w, h) })
}

#[napi]
pub fn gl_tex_storage3d(
    target: u32,
    levels: i32,
    format: u32,
    w: i32,
    h: i32,
    d: i32,
) -> Result<()> {
    with_gl(|gl| unsafe { gl.tex_storage_3d(target, levels, format, w, h, d) })
}

/// Bytes per pixel of a format and type (0 for an unknown pair).
fn pixel_bytes(format: u32, ty: u32) -> usize {
    let channels = match format {
        0x1903 | 0x1906 | 0x1909 | 0x8D94 | 0x1902 => 1, // RED ALPHA LUMINANCE RED_INTEGER DEPTH
        0x8227 | 0x190A | 0x8228 | 0x84F9 => 2, // RG LUMINANCE_ALPHA RG_INTEGER DEPTH_STENCIL
        0x1907 | 0x8D98 => 3,                   // RGB RGB_INTEGER
        0x1908 | 0x8D99 => 4,                   // RGBA RGBA_INTEGER
        _ => return 0,
    };
    match ty {
        0x1400 | 0x1401 => channels,                       // BYTE UNSIGNED_BYTE
        0x1402 | 0x1403 | 0x140B | 0x8D61 => channels * 2, // SHORT USHORT HALF_FLOAT(2)
        0x1404..=0x1406 => channels * 4,                   // INT UINT FLOAT
        0x8363 | 0x8033 | 0x8034 => 2,                     // packed 16-bit
        0x8368 | 0x8C3B | 0x8C3E | 0x84FA => 4,            // packed 32-bit
        0x8DAD => 8,                                       // FLOAT_32_UNSIGNED_INT_24_8_REV
        _ => 0,
    }
}

/// Bytes that GL reads (unpack) or writes (pack) for a `w`×`h`×`d` image of `format` and `ty`,
/// with the pixel store state of the context.
unsafe fn transfer_bytes(
    gl: &glow::Context,
    pack: bool,
    (w, h, d): (i32, i32, i32),
    format: u32,
    ty: u32,
) -> Result<usize> {
    if w <= 0 || h <= 0 || d <= 0 {
        return Ok(0);
    }
    let bpp = pixel_bytes(format, ty);
    if bpp == 0 {
        return Err(err(format!(
            "unsupported pixel format 0x{format:x} and type 0x{ty:x}"
        )));
    }
    let q = |p: u32| gl.get_parameter_i32(p).max(0) as usize;
    // PACK/UNPACK _ALIGNMENT, _ROW_LENGTH, _SKIP_ROWS, _SKIP_PIXELS; UNPACK _IMAGE_HEIGHT, _SKIP_IMAGES
    let (align, row_length, skip_rows, skip_pixels, image_height, skip_images) = if pack {
        (q(0x0D05), q(0x0D02), q(0x0D03), q(0x0D04), 0, 0)
    } else {
        (
            q(0x0CF5),
            q(0x0CF2),
            q(0x0CF3),
            q(0x0CF4),
            q(0x806E),
            q(0x806D),
        )
    };
    let (w, h, d) = (w as usize, h as usize, d as usize);
    let row_pixels = if row_length > 0 { row_length } else { w };
    let row = (row_pixels * bpp).div_ceil(align.max(1)) * align.max(1);
    let rows = if image_height > 0 { image_height } else { h };
    Ok((skip_images + d - 1) * row * rows + (skip_rows + h - 1) * row + (skip_pixels + w) * bpp)
}

/// A typed array for a pixel transfer must hold what GL reads or writes, and no pixel buffer
/// may be bound (GL would take the array's address as an offset into it).
fn check_transfer(
    c: &Ctx,
    pack: bool,
    len: usize,
    size: (i32, i32, i32),
    format: u32,
    ty: u32,
) -> Result<()> {
    unsafe {
        // PIXEL_PACK_BUFFER_BINDING, PIXEL_UNPACK_BUFFER_BINDING
        let binding = if pack { 0x88ED } else { 0x88EF };
        if c.gl.get_parameter_i32(binding) != 0 {
            return Err(err("a pixel buffer is bound: pass a buffer offset"));
        }
        let need = transfer_bytes(&c.gl, pack, size, format, ty)?;
        if len < need {
            return Err(err(format!("pixel data too short: {len} of {need} bytes")));
        }
    }
    Ok(())
}

/// Apply UNPACK_FLIP_Y_WEBGL and UNPACK_PREMULTIPLY_ALPHA_WEBGL to pixels of `w`×`h`(×`d`).
/// Returns the data to upload: borrowed when no change is needed.
#[allow(clippy::too_many_arguments)]
fn unpack<'a>(
    c: &Ctx,
    data: &'a [u8],
    w: i32,
    h: i32,
    d: i32,
    format: u32,
    ty: u32,
    dom: bool,
) -> std::borrow::Cow<'a, [u8]> {
    let flip = *c.flip_y.borrow();
    let premul = *c.premultiply.borrow() && format == RGBA && ty == UNSIGNED_BYTE;
    // Images (ImageBitmap) carry their own orientation and alpha: WebGL ignores both for them.
    if (!flip && !premul) || dom {
        return std::borrow::Cow::Borrowed(data);
    }
    let bpp = pixel_bytes(format, ty);
    if bpp == 0 || w <= 0 || h <= 0 {
        return std::borrow::Cow::Borrowed(data);
    }
    let align = (*c.unpack_alignment.borrow()).max(1) as usize;
    let row = (w as usize * bpp).div_ceil(align) * align;
    let rows = h as usize;
    let image = row * rows;
    let mut out = data.to_vec();
    for layer in 0..d.max(1) as usize {
        let base = layer * image;
        if base + image > out.len() {
            break;
        }
        let img = &mut out[base..base + image];
        if flip {
            for y in 0..rows / 2 {
                let (top, bottom) = img.split_at_mut((rows - 1 - y) * row);
                top[y * row..y * row + row].swap_with_slice(&mut bottom[..row]);
            }
        }
        if premul {
            for y in 0..rows {
                for px in img[y * row..y * row + w as usize * 4].chunks_exact_mut(4) {
                    let a = px[3] as u32;
                    for ch in &mut px[..3] {
                        *ch = ((*ch as u32 * a + 127) / 255) as u8;
                    }
                }
            }
        }
    }
    std::borrow::Cow::Owned(out)
}

/// texImage2D: `data` None allocates; `offset` >= 0 reads from the bound PIXEL_UNPACK_BUFFER.
/// `image` marks pixels of an ImageBitmap (UNPACK_FLIP_Y and PREMULTIPLY do not apply).
#[napi]
#[allow(clippy::too_many_arguments)]
pub fn gl_tex_image2d(
    target: u32,
    level: i32,
    internal: i32,
    w: i32,
    h: i32,
    format: u32,
    ty: u32,
    data: Option<&[u8]>,
    offset: Option<i32>,
    image: Option<bool>,
) -> Result<()> {
    let c = cur()?;
    unsafe {
        match (data, offset) {
            (_, Some(off)) if off >= 0 => c.gl.tex_image_2d(
                target,
                level,
                internal,
                w,
                h,
                0,
                format,
                ty,
                glow::PixelUnpackData::BufferOffset(off as u32),
            ),
            (Some(d), _) => {
                check_transfer(&c, false, d.len(), (w, h, 1), format, ty)?;
                let d = unpack(&c, d, w, h, 1, format, ty, image.unwrap_or(false));
                c.gl.tex_image_2d(
                    target,
                    level,
                    internal,
                    w,
                    h,
                    0,
                    format,
                    ty,
                    glow::PixelUnpackData::Slice(Some(&d)),
                )
            }
            _ => c.gl.tex_image_2d(
                target,
                level,
                internal,
                w,
                h,
                0,
                format,
                ty,
                glow::PixelUnpackData::Slice(None),
            ),
        }
    }
    Ok(())
}

#[napi]
#[allow(clippy::too_many_arguments)]
pub fn gl_tex_sub_image2d(
    target: u32,
    level: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    format: u32,
    ty: u32,
    data: Option<&[u8]>,
    offset: Option<i32>,
    image: Option<bool>,
) -> Result<()> {
    let c = cur()?;
    unsafe {
        let pixels = match (data, offset) {
            (_, Some(off)) if off >= 0 => {
                c.gl.tex_sub_image_2d(
                    target,
                    level,
                    x,
                    y,
                    w,
                    h,
                    format,
                    ty,
                    glow::PixelUnpackData::BufferOffset(off as u32),
                );
                return Ok(());
            }
            (Some(d), _) => {
                check_transfer(&c, false, d.len(), (w, h, 1), format, ty)?;
                unpack(&c, d, w, h, 1, format, ty, image.unwrap_or(false))
            }
            _ => return Ok(()),
        };
        c.gl.tex_sub_image_2d(
            target,
            level,
            x,
            y,
            w,
            h,
            format,
            ty,
            glow::PixelUnpackData::Slice(Some(&pixels)),
        );
    }
    Ok(())
}

#[napi]
#[allow(clippy::too_many_arguments)]
pub fn gl_tex_image3d(
    target: u32,
    level: i32,
    internal: i32,
    w: i32,
    h: i32,
    d: i32,
    format: u32,
    ty: u32,
    data: Option<&[u8]>,
    offset: Option<i32>,
) -> Result<()> {
    let c = cur()?;
    unsafe {
        let src = match (data, offset) {
            (_, Some(off)) if off >= 0 => glow::PixelUnpackData::BufferOffset(off as u32),
            _ => glow::PixelUnpackData::Slice(None),
        };
        match data {
            Some(px) if offset.unwrap_or(-1) < 0 => {
                check_transfer(&c, false, px.len(), (w, h, d), format, ty)?;
                let px = unpack(&c, px, w, h, d, format, ty, false);
                c.gl.tex_image_3d(
                    target,
                    level,
                    internal,
                    w,
                    h,
                    d,
                    0,
                    format,
                    ty,
                    glow::PixelUnpackData::Slice(Some(&px)),
                )
            }
            _ => {
                c.gl.tex_image_3d(target, level, internal, w, h, d, 0, format, ty, src)
            }
        }
    }
    Ok(())
}

#[napi]
#[allow(clippy::too_many_arguments)]
pub fn gl_tex_sub_image3d(
    target: u32,
    level: i32,
    x: i32,
    y: i32,
    z: i32,
    w: i32,
    h: i32,
    d: i32,
    format: u32,
    ty: u32,
    data: Option<&[u8]>,
    offset: Option<i32>,
    image: Option<bool>,
) -> Result<()> {
    let c = cur()?;
    unsafe {
        match (data, offset) {
            (_, Some(off)) if off >= 0 => c.gl.tex_sub_image_3d(
                target,
                level,
                x,
                y,
                z,
                w,
                h,
                d,
                format,
                ty,
                glow::PixelUnpackData::BufferOffset(off as u32),
            ),
            (Some(px), _) => {
                check_transfer(&c, false, px.len(), (w, h, d), format, ty)?;
                let px = unpack(&c, px, w, h, d, format, ty, image.unwrap_or(false));
                c.gl.tex_sub_image_3d(
                    target,
                    level,
                    x,
                    y,
                    z,
                    w,
                    h,
                    d,
                    format,
                    ty,
                    glow::PixelUnpackData::Slice(Some(&px)),
                )
            }
            _ => {}
        }
    }
    Ok(())
}

#[napi]
pub fn gl_compressed_tex_image2d(
    target: u32,
    level: i32,
    internal: i32,
    w: i32,
    h: i32,
    data: &[u8],
) -> Result<()> {
    with_gl(|gl| unsafe {
        gl.compressed_tex_image_2d(target, level, internal, w, h, 0, data.len() as i32, data)
    })
}

#[napi]
#[allow(clippy::too_many_arguments)]
pub fn gl_compressed_tex_sub_image2d(
    target: u32,
    level: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    format: u32,
    data: &[u8],
) -> Result<()> {
    with_gl(|gl| unsafe {
        gl.compressed_tex_sub_image_2d(
            target,
            level,
            x,
            y,
            w,
            h,
            format,
            glow::CompressedPixelUnpackData::Slice(data),
        )
    })
}

#[napi]
#[allow(clippy::too_many_arguments)]
pub fn gl_compressed_tex_image3d(
    target: u32,
    level: i32,
    internal: i32,
    w: i32,
    h: i32,
    d: i32,
    data: &[u8],
) -> Result<()> {
    with_gl(|gl| unsafe {
        gl.compressed_tex_image_3d(target, level, internal, w, h, d, 0, data.len() as i32, data)
    })
}

#[napi]
#[allow(clippy::too_many_arguments)]
pub fn gl_compressed_tex_sub_image3d(
    target: u32,
    level: i32,
    x: i32,
    y: i32,
    z: i32,
    w: i32,
    h: i32,
    d: i32,
    format: u32,
    data: &[u8],
) -> Result<()> {
    with_gl(|gl| unsafe {
        gl.compressed_tex_sub_image_3d(
            target,
            level,
            x,
            y,
            z,
            w,
            h,
            d,
            format,
            glow::CompressedPixelUnpackData::Slice(data),
        )
    })
}

#[napi]
#[allow(clippy::too_many_arguments)]
pub fn gl_copy_tex_image2d(
    target: u32,
    level: i32,
    internal: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Result<()> {
    with_gl(|gl| unsafe { gl.copy_tex_image_2d(target, level, internal, x, y, w, h, 0) })
}

#[napi]
#[allow(clippy::too_many_arguments)]
pub fn gl_copy_tex_sub_image2d(
    target: u32,
    level: i32,
    xoff: i32,
    yoff: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Result<()> {
    with_gl(|gl| unsafe { gl.copy_tex_sub_image_2d(target, level, xoff, yoff, x, y, w, h) })
}

#[napi]
#[allow(clippy::too_many_arguments)]
pub fn gl_copy_tex_sub_image3d(
    target: u32,
    level: i32,
    xoff: i32,
    yoff: i32,
    zoff: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Result<()> {
    with_gl(|gl| unsafe { gl.copy_tex_sub_image_3d(target, level, xoff, yoff, zoff, x, y, w, h) })
}

#[napi]
pub fn gl_renderbuffer_storage(target: u32, format: u32, w: i32, h: i32) -> Result<()> {
    with_gl(|gl| unsafe { gl.renderbuffer_storage(target, format, w, h) })
}

#[napi]
pub fn gl_renderbuffer_storage_multisample(
    target: u32,
    samples: i32,
    format: u32,
    w: i32,
    h: i32,
) -> Result<()> {
    with_gl(|gl| unsafe { gl.renderbuffer_storage_multisample(target, samples, format, w, h) })
}

#[napi]
pub fn gl_framebuffer_texture2d(
    target: u32,
    attachment: u32,
    textarget: u32,
    tex: u32,
    level: i32,
) -> Result<()> {
    with_gl(|gl| unsafe {
        gl.framebuffer_texture_2d(
            target,
            attachment,
            textarget,
            nz(tex).map(glow::NativeTexture),
            level,
        )
    })
}

#[napi]
pub fn gl_framebuffer_texture_layer(
    target: u32,
    attachment: u32,
    tex: u32,
    level: i32,
    layer: i32,
) -> Result<()> {
    with_gl(|gl| unsafe {
        gl.framebuffer_texture_layer(
            target,
            attachment,
            nz(tex).map(glow::NativeTexture),
            level,
            layer,
        )
    })
}

#[napi]
pub fn gl_framebuffer_renderbuffer(
    target: u32,
    attachment: u32,
    rbtarget: u32,
    rb: u32,
) -> Result<()> {
    with_gl(|gl| unsafe {
        gl.framebuffer_renderbuffer(
            target,
            attachment,
            rbtarget,
            nz(rb).map(glow::NativeRenderbuffer),
        )
    })
}

#[napi]
pub fn gl_check_framebuffer_status(target: u32) -> Result<u32> {
    with_gl(|gl| unsafe { gl.check_framebuffer_status(target) })
}

#[napi]
#[allow(clippy::too_many_arguments)]
pub fn gl_blit_framebuffer(
    sx0: i32,
    sy0: i32,
    sx1: i32,
    sy1: i32,
    dx0: i32,
    dy0: i32,
    dx1: i32,
    dy1: i32,
    mask: u32,
    filter: u32,
) -> Result<()> {
    with_gl(|gl| unsafe {
        gl.blit_framebuffer(sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, mask, filter)
    })
}

#[napi]
pub fn gl_invalidate_framebuffer(target: u32, attachments: Vec<u32>) -> Result<()> {
    let c = cur()?;
    let mapped: Vec<u32> = attachments
        .into_iter()
        .map(|a| default_attachment(&c, target, a))
        .collect();
    unsafe { c.gl.invalidate_framebuffer(target, &mapped) };
    Ok(())
}

/// readPixels into `dst`. From the drawing buffer (multisampled), the pixels go through the
/// resolve framebuffer first, as GL cannot read a multisampled buffer.
#[napi]
#[allow(clippy::too_many_arguments)]
pub fn gl_read_pixels(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    format: u32,
    ty: u32,
    dst: Option<Uint8Array>,
    offset: Option<i32>,
) -> Result<()> {
    let c = cur()?;
    let gl = &c.gl;
    unsafe {
        if let Some(off) = offset.filter(|o| *o >= 0) {
            gl.read_pixels(
                x,
                y,
                w,
                h,
                format,
                ty,
                glow::PixelPackData::BufferOffset(off as u32),
            );
            return Ok(());
        }
        let Some(mut dst) = dst else { return Ok(()) };
        let dst: &mut [u8] = dst.as_mut();
        check_transfer(&c, true, dst.len(), (w, h, 1), format, ty)?;
        if c.samples > 0 && c.bound_is_default(READ_FRAMEBUFFER) {
            let fb = c.fb.borrow();
            let (fw, fh) = fb.size;
            let tmp = gl.create_renderbuffer().ok();
            let tmp_fb = gl.create_framebuffer().ok();
            let read_prev = gl.get_parameter_i32(READ_FRAMEBUFFER_BINDING) as u32;
            let draw_prev = gl.get_parameter_i32(FRAMEBUFFER_BINDING) as u32;
            let rb_prev = gl.get_parameter_i32(RENDERBUFFER_BINDING) as u32;
            let scissor = gl.is_enabled(SCISSOR_TEST);
            gl.disable(SCISSOR_TEST);
            gl.bind_renderbuffer(RENDERBUFFER, tmp);
            gl.renderbuffer_storage(RENDERBUFFER, RGBA8, fw, fh);
            gl.bind_framebuffer(DRAW_FRAMEBUFFER, tmp_fb);
            gl.framebuffer_renderbuffer(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, RENDERBUFFER, tmp);
            gl.blit_framebuffer(0, 0, fw, fh, 0, 0, fw, fh, COLOR_BUFFER_BIT, NEAREST);
            gl.bind_framebuffer(READ_FRAMEBUFFER, tmp_fb);
            gl.read_pixels(
                x,
                y,
                w,
                h,
                format,
                ty,
                glow::PixelPackData::Slice(Some(dst)),
            );
            gl.bind_framebuffer(READ_FRAMEBUFFER, nz(read_prev).map(glow::NativeFramebuffer));
            gl.bind_framebuffer(DRAW_FRAMEBUFFER, nz(draw_prev).map(glow::NativeFramebuffer));
            gl.bind_renderbuffer(RENDERBUFFER, nz(rb_prev).map(glow::NativeRenderbuffer));
            if scissor {
                gl.enable(SCISSOR_TEST);
            }
            if let Some(t) = tmp_fb {
                gl.delete_framebuffer(t);
            }
            if let Some(t) = tmp {
                gl.delete_renderbuffer(t);
            }
        } else {
            gl.read_pixels(
                x,
                y,
                w,
                h,
                format,
                ty,
                glow::PixelPackData::Slice(Some(dst)),
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Queries and syncs.

#[napi]
pub fn gl_begin_query(target: u32, query: u32) -> Result<()> {
    let Some(n) = nz(query) else { return Ok(()) };
    with_gl(|gl| unsafe { gl.begin_query(target, glow::NativeQuery(n)) })
}

#[napi]
pub fn gl_end_query(target: u32) -> Result<()> {
    with_gl(|gl| unsafe { gl.end_query(target) })
}

/// A fence, as a number (the pointer); 0 on failure. Only fences made here are passed to GL.
#[napi]
pub fn gl_fence_sync(condition: u32, flags: u32) -> Result<f64> {
    let c = cur()?;
    let Ok(fence) = (unsafe { c.gl.fence_sync(condition, flags) }) else {
        return Ok(0.0);
    };
    let p = fence_ptr(fence);
    c.syncs.borrow_mut().insert(p);
    Ok(p as f64)
}

/// The fence `sync` names, if this context made it and has not deleted it.
fn known_sync(c: &Ctx, sync: f64) -> Option<glow::NativeFence> {
    let p = sync as usize;
    c.syncs.borrow().contains(&p).then(|| fence_of(p))
}

#[napi]
pub fn gl_client_wait_sync(sync: f64, flags: u32, timeout: f64) -> Result<u32> {
    let c = cur()?;
    let Some(fence) = known_sync(&c, sync) else {
        return Ok(0x911D); // WAIT_FAILED
    };
    // WebGL caps the timeout (MAX_CLIENT_WAIT_TIMEOUT_WEBGL); 0 polls.
    let ns = timeout.clamp(0.0, i32::MAX as f64) as i32;
    Ok(unsafe { c.gl.client_wait_sync(fence, flags, ns) })
}

#[napi]
pub fn gl_wait_sync(sync: f64) -> Result<()> {
    let c = cur()?;
    if let Some(fence) = known_sync(&c, sync) {
        unsafe { c.gl.wait_sync(fence, 0, TIMEOUT_IGNORED) };
    }
    Ok(())
}

#[napi]
pub fn gl_get_sync_parameter(sync: f64, pname: u32) -> Result<i32> {
    let c = cur()?;
    Ok(match known_sync(&c, sync) {
        Some(fence) => unsafe { c.gl.get_sync_parameter_i32(fence, pname) },
        None => 0,
    })
}

#[napi]
pub fn gl_delete_sync(sync: f64) -> Result<()> {
    let c = cur()?;
    if let Some(fence) = known_sync(&c, sync) {
        c.syncs.borrow_mut().remove(&(sync as usize));
        unsafe { c.gl.delete_sync(fence) };
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Image decoding for createImageBitmap and image textures (src/gl/images.js).

#[napi(object)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// RGBA, 8 bits per channel, rows top down.
    pub data: Buffer,
}

pub struct DecodeTask {
    bytes: Vec<u8>,
    flip_y: bool,
    premultiply: bool,
}

impl napi::Task for DecodeTask {
    type Output = (u32, u32, Vec<u8>);
    type JsValue = DecodedImage;

    fn compute(&mut self) -> Result<Self::Output> {
        let data = skia_safe::Data::new_copy(&self.bytes);
        let image = Image::from_encoded(data).ok_or_else(|| err("the image does not decode"))?;
        let (w, h) = (image.width(), image.height());
        let alpha = if self.premultiply {
            AlphaType::Premul
        } else {
            AlphaType::Unpremul
        };
        let info = skia_safe::ImageInfo::new((w, h), ColorType::RGBA8888, alpha, None);
        let row = w as usize * 4;
        let mut pixels = vec![0u8; row * h as usize];
        if !image.read_pixels(
            &info,
            &mut pixels,
            row,
            (0, 0),
            skia_safe::image::CachingHint::Disallow,
        ) {
            return Err(err("the image does not decode"));
        }
        if self.flip_y {
            let rows = h as usize;
            for y in 0..rows / 2 {
                let (top, bottom) = pixels.split_at_mut((rows - 1 - y) * row);
                top[y * row..y * row + row].swap_with_slice(&mut bottom[..row]);
            }
        }
        Ok((w as u32, h as u32, pixels))
    }

    fn resolve(
        &mut self,
        _env: napi::Env,
        (width, height, data): Self::Output,
    ) -> Result<DecodedImage> {
        Ok(DecodedImage {
            width,
            height,
            data: data.into(),
        })
    }
}

/// Decode an encoded image (PNG, JPEG, WebP, GIF's first frame...) on a worker thread.
#[napi]
pub fn decode_image(
    bytes: &[u8],
    flip_y: Option<bool>,
    premultiply: Option<bool>,
) -> AsyncTask<DecodeTask> {
    AsyncTask::new(DecodeTask {
        bytes: bytes.to_vec(),
        flip_y: flip_y.unwrap_or(false),
        premultiply: premultiply.unwrap_or(false),
    })
}
