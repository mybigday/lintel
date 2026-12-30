//! The render thread (§7): owns the scene, applies transactions, ticks animations,
//! runs layout, paints and presents. JS never waits for it.

use std::collections::{HashMap, VecDeque};
use std::ffi::CString;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use glutin::{
    config::{ConfigTemplateBuilder, GlConfig},
    context::{ContextApi, ContextAttributesBuilder, NotCurrentGlContext, PossiblyCurrentContext},
    display::{Display, GlDisplay},
    surface::{
        GlSurface, Surface as GlWindowSurface, SurfaceAttributesBuilder, SwapInterval,
        WindowSurface,
    },
};
use napi::bindgen_prelude::{Float64Array, Uint32Array, Unknown};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use skia_safe::{gpu, ColorType, EncodedImageFormat, Image, Surface};

use crate::anim::{Animator, Spec};
use crate::image::{ImageLoader, Loaded, Request, TextureCache};
use crate::lottie::Lotties;
use crate::paint::{self, LayerCache, PaintCtx};
use crate::scene::{Kind, Scene, SideEffects, Tag, Transaction};
use crate::schema::*;
use crate::scroll::{PointerInput, PointerUse, Scrolls, WHEEL_LINE};
use crate::svg::Svgs;
use crate::text::{self, Fonts};
use crate::text_input::{ImeArea, Inputs};
use crate::video::{VideoMsg, Videos};
#[cfg(feature = "webview")]
use crate::webview::WebCmd;
use crate::window::HostWindow;

pub type EventArgs = (Uint32Array, Float64Array, Vec<String>);
pub type EventFn =
    ThreadsafeFunction<EventArgs, Unknown<'static>, EventArgs, napi::Status, false, true>;
pub type FrameFn = ThreadsafeFunction<f64, Unknown<'static>, f64, napi::Status, false, true>;

/// Where the encoded snapshot (or why it failed) goes.
pub type SnapshotReply = Sender<Result<Vec<u8>, String>>;

/// How a snapshot is encoded: PNG at full size, or JPEG (`quality` 0–100), scaled by `scale`.
#[derive(Clone, Copy, Debug)]
pub struct SnapshotEncoding {
    pub jpeg: bool,
    pub quality: u32,
    pub scale: f32,
}

/// A picture of one node and its children alone (react-native-view-shot `captureRef`): drawn
/// in the node's own space, without its transform or opacity and without what is over it.
#[derive(Clone, Copy, Debug)]
pub struct NodeShot {
    pub tag: Tag,
    /// Size in logical px (pixels: times the window scale); None: the node's size.
    pub size: Option<(f32, f32)>,
    pub background: Option<skia_safe::Color>,
}

impl SnapshotEncoding {
    fn encode(&self, image: &skia_safe::Image) -> Result<Vec<u8>, String> {
        let scale = if self.scale.is_finite() && self.scale > 0.0 {
            self.scale.min(1.0)
        } else {
            1.0
        };
        let width = ((image.width() as f32 * scale).round() as i32).max(1);
        let height = ((image.height() as f32 * scale).round() as i32).max(1);
        let scaled;
        let image = if width == image.width() && height == image.height() {
            image
        } else {
            let mut surface = skia_safe::surfaces::raster_n32_premul((width, height))
                .ok_or("no surface to scale the frame")?;
            surface.canvas().draw_image_rect_with_sampling_options(
                image,
                None,
                skia_safe::Rect::from_iwh(width, height),
                skia_safe::SamplingOptions::new(
                    skia_safe::FilterMode::Linear,
                    skia_safe::MipmapMode::None,
                ),
                &skia_safe::Paint::default(),
            );
            scaled = surface.image_snapshot();
            &scaled
        };
        let (format, quality) = if self.jpeg {
            (EncodedImageFormat::JPEG, Some(self.quality.min(100)))
        } else {
            (EncodedImageFormat::PNG, None)
        };
        let data = image.encode(None, format, quality);
        data.map(|d| d.as_bytes().to_vec())
            .ok_or_else(|| format!("{format:?} encode failed"))
    }
}

pub enum Msg {
    Tx(Transaction),
    /// A WebRTC event for JS, as JSON (rtc.rs).
    #[cfg_attr(not(feature = "webrtc"), allow(dead_code))]
    Rtc(String),
    Command {
        tag: Tag,
        name: String,
        args: Vec<f64>,
        /// String arguments (Rive names and values).
        #[cfg_attr(not(feature = "rive"), allow(dead_code))]
        strs: Vec<String>,
    },
    AnimStart {
        id: u32,
        tag: Tag,
        specs: Vec<Spec>,
    },
    AnimStop(u32),
    AnimApplyEnd(u32),
    SetEvents(Option<EventFn>),
    SetOnFrame(Option<FrameFn>),
    RequestFrame,
    Window(Arc<dyn HostWindow>),
    /// An event of a web view, from the platform thread (native/src/webview.rs).
    #[cfg_attr(not(feature = "webview"), allow(dead_code))]
    Web {
        tag: Tag,
        kind: u32,
        a: f64,
        s: String,
    },
    /// A frame of a WPE web view, from the platform thread (native/src/webview/wpe.rs).
    #[cfg(wpe)]
    WebFrame {
        tag: Tag,
        view: u64,
        frame: crate::webview::Frame,
    },
    Resize {
        width: u32,
        height: u32,
        scale: f64,
    },
    /// `mods`: the modifier keys held (`text_input::MOD_*`), for the web views.
    Pointer {
        phase: u32,
        id: u32,
        x: f32,
        y: f32,
        mods: u32,
    },
    /// The middle or the secondary (right) mouse button (`platform::BUTTON_*`) went down or up
    /// at (x, y), in logical px. A web view under it takes it; else the secondary button's
    /// release goes to the app's `contextmenu` listeners (src/renderer/events.js).
    MouseButton {
        button: u32,
        down: bool,
        x: f32,
        y: f32,
        mods: u32,
    },
    /// A mouse wheel or touchpad scroll at (x, y). Deltas in logical px, or in lines.
    Wheel {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        lines: bool,
        mods: u32,
    },
    /// A key press (and its repeats): web `KeyboardEvent.key` name, the text it types, and
    /// modifier bits (text_input.rs).
    Key {
        key: String,
        text: String,
        mods: u32,
    },
    Ime(crate::text_input::Ime),
    /// Every key down (and its repeats) and up in the window, focused input or not, for the
    /// app's global key listeners (react-native-global-keyevent): web `key` and `code` names.
    Keyboard {
        down: bool,
        repeat: bool,
        key: String,
        code: String,
        mods: u32,
    },
    Close,
    /// The window got (true) or lost the keyboard focus
    Focus(bool),
    ImageLoaded(Loaded),
    #[cfg_attr(not(feature = "video"), allow(dead_code))]
    Video(VideoMsg),
    Lottie(crate::lottie::Loaded),
    #[cfg(feature = "rive")]
    Rive(crate::rive::Loaded),
    RegisterFont {
        family: String,
        data: Vec<u8>,
        /// Replace the family's earlier faces (Fonts::register).
        replace: bool,
    },
    /// A WebGL context finished a frame (native/src/webgl.rs).
    GlFrame,
    /// Encode the next painted frame (`lib.rs` `snapshot`, `screenshot`), or only one node's
    /// subtree (`capture_node`).
    Snapshot {
        encoding: SnapshotEncoding,
        node: Option<NodeShot>,
        reply: SnapshotReply,
    },
    Shutdown,
}

#[derive(Default)]
pub struct EventBatch {
    pub ops: Vec<u32>,
    pub nums: Vec<f64>,
    pub strings: Vec<String>,
}

impl EventBatch {
    fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
    pub fn string(&mut self, s: String) -> u32 {
        self.strings.push(s);
        (self.strings.len() - 1) as u32
    }
    #[cfg_attr(not(feature = "video"), allow(dead_code))]
    pub fn video(&mut self, tag: Tag, kind: u32, nums: [f64; 3], message: &str) {
        let s = self.string(message.to_string());
        self.ops.extend([EV_VIDEO, tag, kind, s]);
        self.nums.extend(nums);
    }
    pub fn lottie(&mut self, tag: Tag, kind: u32, a: f64, message: &str) {
        let s = self.string(message.to_string());
        self.ops.extend([EV_LOTTIE, tag, kind, s]);
        self.nums.push(a);
    }
    /// ops [EV, tag, kind, str], nums [a] (native/src/webview.rs).
    #[cfg(feature = "webview")]
    pub fn web(&mut self, tag: Tag, kind: u32, a: f64, s: String) {
        let s = self.string(s);
        self.ops.extend([EV_WEB, tag, kind, s]);
        self.nums.push(a);
    }
    /// ops [EV, tag, kind, str1, str2], nums [a] (native/src/rive.rs).
    #[cfg(feature = "rive")]
    pub fn rive(&mut self, tag: Tag, kind: u32, a: f64, s1: &str, s2: &str) {
        let s1 = self.string(s1.to_string());
        let s2 = self.string(s2.to_string());
        self.ops.extend([EV_RIVE, tag, kind, s1, s2]);
        self.nums.push(a);
    }
}

#[derive(Clone, Default, Debug)]
pub struct Stats {
    pub frames: u64,
    pub missed_vblanks: u64,
    pub p50_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub last_apply_ms: f64,
    pub last_layout_ms: f64,
    pub last_paint_ms: f64,
    /// Maximum of each phase since the last reset (A7: cost of one large commit).
    pub max_apply_ms: f64,
    pub max_layout_ms: f64,
    pub max_paint_ms: f64,
    /// Video frame import on the render thread (copy path: map + copy).
    pub max_video_ms: f64,
    pub last_present_ms: f64,
    pub layer_hits: u64,
    pub layer_misses: u64,
    pub interval_ms: f64,
    /// Time from createRoot to the end of the first present (A6).
    pub first_present_ms: f64,
    pub font_init_ms: f64,
}

/// State the JS thread reads synchronously.
#[derive(Default)]
pub struct Shared {
    /// tag → [x, y, width, height, pageX, pageY]
    pub layouts: Mutex<HashMap<Tag, [f64; 6]>>,
    pub stats: Mutex<Stats>,
    pub reset_stats: AtomicBool,
}

pub enum Backend {
    Window,
    Offscreen,
}

struct Gpu {
    window: Arc<dyn HostWindow>,
    // Owns the EGL display; it must outlive the surface and context.
    _display: Display,
    surface: GlWindowSurface<WindowSurface>,
    context: PossiblyCurrentContext,
    gr: gpu::DirectContext,
    sk: Surface,
    fb_info: gpu::gl::FramebufferInfo,
    samples: usize,
    stencil: usize,
    /// The GLView frames: the WebGL contexts share textures with this context.
    webgl: crate::webgl::RenderGl,
    /// swap_buffers waits for vblank; without swap control the loop sleeps to the frame time.
    vsync: bool,
}

impl Drop for Gpu {
    fn drop(&mut self) {
        crate::webgl::retract_share();
    }
}

pub struct Renderer {
    rx: Receiver<Msg>,
    tx: Sender<Msg>,
    shared: Arc<Shared>,
    origin: Instant,
    scene: Scene,
    anim: Animator,
    fonts: Fonts,
    loader: ImageLoader,
    images: HashMap<Tag, Image>,
    image_uris: HashMap<Tag, String>,
    textures: TextureCache,
    layers: HashMap<Tag, LayerCache>,
    /// Declared before `gpu`: it releases GL textures, so it must drop first.
    videos: Videos,
    lotties: Lotties,
    #[cfg(feature = "rive")]
    rives: crate::rive::Rives,
    /// The web views (on the platform thread) and the last box each was sent.
    #[cfg(feature = "webview")]
    webs: HashMap<Tag, Option<([f32; 4], bool)>>,
    /// The frames of the WPE web views (empty without the `wpe` feature).
    web_frames: crate::web_frames::WebFrames,
    /// Which WPE view takes the pointer and the keys.
    #[cfg(wpe)]
    web_input: WebInput,
    svgs: Svgs,
    scrolls: Scrolls,
    inputs: Inputs,
    gpu: Option<Gpu>,
    raster: Option<Surface>,
    /// The window's software path: `raster` copied to the window (soft_present.rs).
    soft: Option<crate::soft_present::SoftPresent>,
    events: EventBatch,
    on_event: Option<EventFn>,
    on_frame: Option<FrameFn>,
    frame_requested: bool,
    scale: f32,
    phys: (u32, u32),
    interval: Duration,
    /// False until the monitor reports its refresh rate; until then we learn it from FIFO swaps.
    interval_known: bool,
    last_present: Option<Instant>,
    /// Start of the current frame. A frame that started long after the last present waited for
    /// work (for example the next video sample), so its interval says nothing about vblank.
    frame_start: Instant,
    intervals: VecDeque<f64>,
    content_gen: u64,
    snapshots: Vec<(SnapshotEncoding, SnapshotReply)>,
    node_shots: Vec<(NodeShot, SnapshotEncoding, SnapshotReply)>,
    stats: Stats,
    running: bool,
    /// The last hover move went to JS: the next one (or leaving the window) goes too, so JS
    /// sees the pointer leave.
    hover_to_js: bool,
}

impl Renderer {
    pub fn new(
        rx: Receiver<Msg>,
        tx: Sender<Msg>,
        shared: Arc<Shared>,
        backend: Backend,
        origin: Instant,
        width: f32,
        height: f32,
        scale: f32,
    ) -> Renderer {
        let loader_tx = tx.clone();
        let loader = ImageLoader::new(2, move |l| {
            let _ = loader_tx.send(Msg::ImageLoaded(l));
        });
        let phys = ((width * scale) as u32, (height * scale) as u32);
        let font_init_ms;
        let videos = Videos::new(tx.clone());
        let lotties = Lotties::new(tx.clone());
        #[cfg(feature = "rive")]
        let rives = crate::rive::Rives::new(tx.clone());
        let raster = match backend {
            Backend::Offscreen => {
                skia_safe::surfaces::raster_n32_premul((phys.0 as i32, phys.1 as i32))
            }
            Backend::Window => None,
        };
        Renderer {
            rx,
            tx,
            shared,
            origin,
            scene: Scene::new(width, height),
            anim: Animator::default(),
            fonts: {
                let t = Instant::now();
                let f = Fonts::new();
                font_init_ms = t.elapsed().as_secs_f64() * 1000.0;
                f
            },
            loader,
            images: HashMap::new(),
            image_uris: HashMap::new(),
            textures: TextureCache::new(64),
            layers: HashMap::new(),
            videos,
            lotties,
            #[cfg(feature = "rive")]
            rives,
            #[cfg(feature = "webview")]
            webs: HashMap::new(),
            web_frames: Default::default(),
            #[cfg(wpe)]
            web_input: WebInput::default(),
            svgs: Svgs::new(),
            scrolls: Scrolls::default(),
            inputs: Inputs::default(),
            gpu: None,
            raster,
            soft: None,
            events: EventBatch::default(),
            on_event: None,
            on_frame: None,
            frame_requested: false,
            scale,
            phys,
            interval: Duration::from_micros(16_667),
            interval_known: false,
            last_present: None,
            frame_start: Instant::now(),
            intervals: VecDeque::new(),
            content_gen: 1,
            snapshots: Vec::new(),
            node_shots: Vec::new(),
            stats: Stats {
                font_init_ms,
                ..Stats::default()
            },
            running: true,
            hover_to_js: false,
        }
    }

    fn now_ms(&self, t: Instant) -> f64 {
        t.duration_since(self.origin).as_secs_f64() * 1000.0
    }

    fn ready(&self) -> bool {
        self.gpu.is_some() || self.raster.is_some()
    }

    fn needs_frame(&self) -> bool {
        self.ready()
            && (self.scene.paint_dirty
                || self.scene.layout_dirty
                || self.anim.is_running()
                || self.lotties.is_running()
                || self.rives_running()
                || self.scrolls.is_active()
                || self.frame_requested
                || !self.snapshots.is_empty()
                || !self.node_shots.is_empty())
    }

    #[cfg(feature = "rive")]
    fn rives_running(&self) -> bool {
        self.rives.is_running()
    }
    #[cfg(not(feature = "rive"))]
    fn rives_running(&self) -> bool {
        false
    }

    pub fn run(mut self) {
        crate::os::set_thread_priority(crate::os::Priority::Render);
        if self.raster.is_some() {
            // Offscreen: no window will come, so the backend is known now.
            self.videos_ready();
            self.webs_ready();
        }
        while self.running {
            // Sleep until there is work. With work, take everything that is already queued.
            if !self.needs_frame() {
                let now = Instant::now();
                let timeout = if !self.events.is_empty() {
                    Duration::ZERO
                } else if let Some(at) = self.inputs.next_blink(now) {
                    at.saturating_duration_since(now)
                } else {
                    Duration::from_secs(3600)
                };
                match self.rx.recv_timeout(timeout) {
                    Ok(msg) => self.handle(msg),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            while let Ok(msg) = self.rx.try_recv() {
                self.handle(msg);
            }
            if self.inputs.blink(Instant::now()) {
                // Only the caret changes: repaint, no layout.
                self.scene.paint_dirty = true;
                self.content_gen += 1;
            }
            if !self.running {
                break;
            }
            if self.needs_frame() {
                self.frame();
            }
            self.flush_events();
        }
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Tx(tx) => {
                let t0 = Instant::now();
                let mut fx = SideEffects::default();
                self.scene.apply(&tx, &mut fx);
                if std::mem::take(&mut self.scene.touched_all) {
                    self.content_gen += 1;
                    self.scene.touched.clear();
                } else {
                    let touched = std::mem::take(&mut self.scene.touched);
                    self.invalidate_layers(touched);
                }
                for (tag, uri) in fx.image_requests {
                    self.request_image(tag, uri);
                }
                for tag in fx.media_props {
                    match self.scene.nodes.get(&tag) {
                        Some(node) if node.kind == Kind::Lottie => {
                            self.lotties.sync(tag, &node.style)
                        }
                        Some(node) => self.videos.sync(tag, &node.style),
                        None => {}
                    }
                }
                for (tag, json) in fx.lottie_sources {
                    self.lotties.load(tag, json);
                }
                #[cfg(feature = "rive")]
                for (tag, json) in fx.rive_sources {
                    if self.rives.source(tag, &json, &mut self.events) {
                        self.content_gen += 1;
                    }
                }
                #[cfg(feature = "webview")]
                for (tag, json) in fx.web_configs {
                    self.webs.entry(tag).or_insert(None);
                    #[cfg(wpe)]
                    self.web_input
                        .takes
                        .insert(tag, crate::webview::Config::parse(&json).input);
                    web_send(WebCmd::Config { tag, json });
                    #[cfg(wpe)]
                    if self.web_input.gpu_known && !self.web_input.on {
                        self.wpe_gpu();
                    }
                    // The view gets its box after the next paint.
                    self.scene.paint_dirty = true;
                }
                for (tag, xml) in fx.svg_sources {
                    self.svgs.set(tag, &xml, &self.fonts);
                }
                for tag in fx.deleted {
                    #[cfg(feature = "webview")]
                    if self.webs.remove(&tag).is_some() {
                        // Frames first: the view's EGLImages go with it.
                        self.web_frames.remove(tag);
                        #[cfg(wpe)]
                        self.web_input.remove(tag);
                        web_send(WebCmd::Remove { tag });
                    }
                    self.videos.remove(tag);
                    self.lotties.remove(tag);
                    #[cfg(feature = "rive")]
                    self.rives.remove(tag);
                    self.svgs.remove(tag);
                    self.scrolls.remove(tag);
                    self.inputs.remove(&mut self.scene, tag);
                    self.images.remove(&tag);
                    self.image_uris.remove(&tag);
                    self.layers.remove(&tag);
                    self.shared.layouts.lock().unwrap().remove(&tag);
                }
                self.stats.last_apply_ms = t0.elapsed().as_secs_f64() * 1000.0;
                self.stats.max_apply_ms = self.stats.max_apply_ms.max(self.stats.last_apply_ms);
            }
            Msg::Command {
                tag, name, args, ..
            } if name == "scrollTo" => {
                let arg = |i: usize| args.get(i).copied().unwrap_or(0.0);
                let now = self.now_ms(Instant::now());
                self.scrolls.scroll_to(
                    &mut self.scene,
                    tag,
                    [arg(0) as f32, arg(1) as f32],
                    arg(2) != 0.0,
                    now,
                    &mut self.events,
                );
            }
            Msg::Command { tag, name, .. } if name == "focus" => {
                self.inputs.focus(&mut self.scene, tag, &mut self.events)
            }
            Msg::Command { tag, name, .. } if name == "blur" => {
                self.inputs.blur(&mut self.scene, tag, &mut self.events)
            }
            Msg::Command {
                tag, name, args, ..
            } if name == "setSelection" => {
                self.inputs
                    .set_selection(&mut self.scene, tag, &args, &mut self.events)
            }
            #[cfg(feature = "webview")]
            Msg::Command {
                tag, name, strs, ..
            } if self.webs.contains_key(&tag) => {
                web_send(WebCmd::Command { tag, name, strs });
            }
            #[cfg(feature = "webview")]
            Msg::Web { tag, kind, a, s } => self.events.web(tag, kind, a, s),
            #[cfg(wpe)]
            Msg::WebFrame { tag, view, frame } => {
                let gr = self.gpu.as_mut().map(|g| &mut g.gr);
                if self.web_frames.frame(gr, tag, view, frame) {
                    self.invalidate_layers([tag]);
                    self.scene.paint_dirty = true;
                }
            }
            #[cfg(not(feature = "webview"))]
            Msg::Web { .. } => {}
            #[cfg(feature = "rive")]
            Msg::Command {
                tag,
                name,
                args,
                strs,
            } if self.rives.get(&tag).is_some() => {
                self.rives
                    .command(tag, &name, &args, &strs, &mut self.events);
                self.scene.paint_dirty = true;
            }
            Msg::Command {
                tag, name, args, ..
            } => {
                if self.lotties.command(tag, &name, &args, &mut self.events) {
                    self.scene.paint_dirty = true;
                } else {
                    self.videos.command(tag, &name, &args);
                }
            }
            Msg::RegisterFont {
                family,
                data,
                replace,
            } => match self.fonts.register(&family, &data, replace) {
                Ok(_) => self.scene.invalidate_text(),
                Err(e) => eprintln!("[lintel] registerFont: {e}"),
            },
            #[cfg(feature = "rive")]
            Msg::Rive(l) => {
                if self.rives.loaded(l, &mut self.events) {
                    self.content_gen += 1;
                    self.scene.paint_dirty = true;
                }
            }
            Msg::Lottie(l) => {
                if self.lotties.loaded(l, &mut self.events) {
                    self.content_gen += 1;
                    self.scene.paint_dirty = true;
                }
            }
            Msg::GlFrame => {
                self.invalidate_kind(Kind::GlView);
                self.scene.paint_dirty = true;
            }
            Msg::Video(m) => {
                if self.videos.message(m, &mut self.events) {
                    self.scene.paint_dirty = true;
                }
            }
            Msg::AnimStart { id, tag, specs } => {
                self.anim.start(id, tag, specs);
                self.update_layers();
            }
            Msg::AnimStop(id) => {
                self.anim.stop(id, &mut self.scene);
                self.update_layers();
            }
            Msg::AnimApplyEnd(id) => {
                self.anim.apply_end(id, &mut self.scene);
                self.content_gen += 1;
            }
            Msg::SetEvents(f) => self.on_event = f,
            Msg::SetOnFrame(f) => self.on_frame = f,
            Msg::RequestFrame => self.frame_requested = true,
            Msg::Window(w) => {
                if let Err(e) = self.init_gpu(w.clone()) {
                    eprintln!("[lintel] GL init failed: {e}");
                    self.init_software(w);
                }
                self.videos_ready();
                self.webs_ready();
            }
            Msg::Resize {
                width,
                height,
                scale,
            } => {
                self.scale = scale as f32;
                self.phys = (width.max(1), height.max(1));
                self.scene
                    .resize(width as f32 / self.scale, height as f32 / self.scale);
                self.resize_surface();
                self.content_gen += 1;
            }
            Msg::Pointer {
                phase,
                id,
                x,
                y,
                mods,
            } => {
                #[cfg(wpe)]
                if self.web_pointer(phase, id, x, y, mods) {
                    return;
                }
                #[cfg(not(wpe))]
                let _ = mods;
                if phase >= crate::platform::PHASE_HOVER {
                    // Hover moves and leaving the window go to Rive listeners, and to JS while
                    // the pointer is over a view that listens to hover (and once more as it
                    // leaves one, for pointer leave).
                    let path = paint::hit_test(&self.scene, x, y);
                    #[cfg(feature = "rive")]
                    if self.rives.has_players() {
                        self.rives.pointer(&self.scene, phase, id, [x, y], &path);
                    }
                    let over = phase == crate::platform::PHASE_HOVER
                        && path
                            .iter()
                            .any(|t| self.scene.nodes.get(t).is_some_and(|n| n.style.on_hover));
                    if over || self.hover_to_js {
                        let path = if over { path } else { Vec::new() };
                        let now = self.now_ms(Instant::now());
                        let e = &mut self.events;
                        e.ops.extend([EV_POINTER, phase, id, path.len() as u32]);
                        e.ops.extend(path);
                        e.nums.extend([x as f64, y as f64, now]);
                    }
                    self.hover_to_js = over;
                    return;
                }
                let path = paint::hit_test(&self.scene, x, y);
                #[cfg(feature = "rive")]
                self.rives.pointer(&self.scene, phase, id, [x, y], &path);
                let now = self.now_ms(Instant::now());
                let input = PointerInput {
                    phase,
                    id,
                    pos: [x, y],
                    now_ms: now,
                };
                self.inputs
                    .pointer(&mut self.scene, phase, id, [x, y], &path, &mut self.events);
                let used = self
                    .scrolls
                    .pointer(&mut self.scene, input, &path, &mut self.events);
                let phase = match used {
                    PointerUse::Forward => phase,
                    // A scroll view took the gesture: the JS responder ends.
                    PointerUse::Claimed => 4,
                    PointerUse::Consumed => return,
                };
                let e = &mut self.events;
                e.ops.extend([EV_POINTER, phase, id, path.len() as u32]);
                e.ops.extend(path);
                e.nums.extend([x as f64, y as f64, now]);
            }
            Msg::Wheel {
                x,
                y,
                dx,
                dy,
                lines,
                mods,
            } => {
                let path = paint::hit_test(&self.scene, x, y);
                let now = self.now_ms(Instant::now());
                let unit = if lines { WHEEL_LINE } else { 1.0 };
                #[cfg(wpe)]
                if let Some((tag, [lx, ly])) = self.web_at(&path, x, y) {
                    web_send(WebCmd::Wheel {
                        tag,
                        x: lx,
                        y: ly,
                        dx: dx * unit,
                        dy: dy * unit,
                        mods,
                    });
                    return;
                }
                #[cfg(not(wpe))]
                let _ = mods;
                let scrolled = self.scrolls.wheel(
                    &mut self.scene,
                    &path,
                    [dx * unit, dy * unit],
                    now,
                    &mut self.events,
                );
                // A wheel no scroll view took goes to JS when a view on the path listens.
                let listens = |t: &Tag| self.scene.nodes.get(t).is_some_and(|n| n.style.on_wheel);
                if !scrolled && path.iter().any(listens) {
                    let e = &mut self.events;
                    e.ops.extend([EV_WHEEL, path.len() as u32]);
                    e.ops.extend(&path);
                    e.nums.extend([
                        x as f64,
                        y as f64,
                        (dx * unit) as f64,
                        (dy * unit) as f64,
                        now,
                    ]);
                }
            }
            #[cfg(wpe)]
            Msg::Key { key, text, .. } if self.web_input.focus.is_some() => {
                if let Some(keysym) = keysym(&key, &text) {
                    for pressed in [true, false] {
                        web_send(WebCmd::Key { keysym, pressed });
                    }
                }
            }
            Msg::Key { key, text, mods } => {
                self.inputs
                    .key(&mut self.scene, &key, &text, mods, &mut self.events)
            }
            Msg::Ime(ime) => self.inputs.ime(&mut self.scene, ime, &mut self.events),
            Msg::Keyboard {
                down,
                repeat,
                key,
                code,
                mods,
            } => {
                // ops [EV, flags (1 down, 2 repeat), mods, key str, code str]
                let (key, code) = (self.events.string(key), self.events.string(code));
                let flags = down as u32 | (repeat as u32) << 1;
                self.events
                    .ops
                    .extend([EV_KEYBOARD, flags, mods, key, code]);
            }
            Msg::MouseButton {
                button,
                down,
                x,
                y,
                mods,
            } => {
                #[cfg(wpe)]
                if self.web_button(button, down, x, y, mods) {
                    return;
                }
                #[cfg(not(wpe))]
                let _ = mods;
                if button == crate::platform::BUTTON_SECONDARY && !down {
                    // ops [EV], nums [x, y]
                    self.events.ops.push(EV_CONTEXT_MENU);
                    self.events.nums.extend([x as f64, y as f64]);
                }
            }
            Msg::Close => self.events.ops.push(EV_CLOSE),
            // ops [EV, 1 focused | 0]
            Msg::Focus(on) => self.events.ops.extend([EV_FOCUS, on as u32]),
            Msg::Rtc(json) => {
                let s = self.events.string(json);
                self.events.ops.extend([EV_RTC, s]);
            }
            Msg::ImageLoaded(l) => self.image_loaded(l),
            Msg::Snapshot {
                encoding,
                node: None,
                reply,
            } => self.snapshots.push((encoding, reply)),
            Msg::Snapshot {
                encoding,
                node: Some(shot),
                reply,
            } => self.node_shots.push((shot, encoding, reply)),
            Msg::Shutdown => self.running = false,
        }
    }

    /// Tell the window where the IME may compose.
    fn set_ime(&self, area: ImeArea) {
        if let Some(g) = &self.gpu {
            g.window.set_ime(area);
        }
    }

    /// Animated nodes get a compositor layer; others lose theirs. So does an animated node with
    /// an animated node below it (a standby container and its reverse-scale wrapper): its layer
    /// would keep the inner node as it was when the layer was drawn.
    fn update_layers(&mut self) {
        let animated: std::collections::HashSet<Tag> =
            self.anim.anims.values().map(|a| a.tag).collect();
        let mut has_animated_below = std::collections::HashSet::new();
        for &tag in &animated {
            let mut up = self.scene.nodes.get(&tag).and_then(|n| n.parent);
            while let Some(p) = up {
                if !has_animated_below.insert(p) {
                    break;
                }
                up = self.scene.nodes.get(&p).and_then(|n| n.parent);
            }
        }
        let layered = |t: &Tag| animated.contains(t) && !has_animated_below.contains(t);
        for node in self.scene.nodes.values_mut() {
            node.layer = layered(&node.tag);
        }
        self.layers.retain(|t, _| layered(t));
        self.scene.paint_dirty = true;
    }

    fn request_image(&mut self, tag: Tag, uri: String) {
        self.image_uris.insert(tag, uri.clone());
        if let Some(img) = self.textures.get(&uri) {
            self.images.insert(tag, img.clone());
            self.image_event(tag, 1, img.width(), img.height(), uri);
            return;
        }
        self.images.remove(&tag);
        self.loader.request(Request {
            tag,
            uri,
            max_size: (self.phys.0 as i32, self.phys.1 as i32),
        });
    }

    fn image_loaded(&mut self, l: Loaded) {
        // The source may have changed while loading.
        if self.image_uris.get(&l.tag) != Some(&l.uri) {
            return;
        }
        match l.result {
            Ok(raster) => {
                let img = match self.gpu.as_mut() {
                    Some(g) => gpu::images::texture_from_image(
                        &mut g.gr,
                        &raster,
                        gpu::Mipmapped::Yes,
                        gpu::Budgeted::Yes,
                    )
                    .unwrap_or(raster),
                    None => raster,
                };
                self.textures.put(l.uri.clone(), img.clone());
                self.image_event(l.tag, 1, img.width(), img.height(), l.uri);
                self.images.insert(l.tag, img);
                self.content_gen += 1;
                self.scene.paint_dirty = true;
            }
            Err(msg) => self.image_event(l.tag, 2, 0, 0, msg),
        }
    }

    /// Start the video nodes that were committed before the backend was known.
    fn videos_ready(&mut self) {
        for tag in self.videos.set_ready() {
            if let Some(node) = self.scene.nodes.get(&tag) {
                self.videos.sync(tag, &node.style);
            }
        }
    }

    /// The GPU is known: the WPE web views, if any, hear of it.
    fn webs_ready(&mut self) {
        #[cfg(wpe)]
        {
            self.web_input.gpu_known = true;
            if !self.webs.is_empty() {
                self.wpe_gpu();
            }
        }
    }

    /// Tell the WPE web views which EGL display their frames go to (none: offscreen). Only
    /// once there is a view: with WebKitGTK (`webview::wpe()`) there is nothing to tell.
    #[cfg(wpe)]
    fn wpe_gpu(&mut self) {
        use glutin::display::{AsRawDisplay, RawDisplay};
        if !crate::webview::wpe() {
            return;
        }
        self.web_input.on = true;
        let egl_display = match self.gpu.as_ref().map(|g| g._display.raw_display()) {
            Some(RawDisplay::Egl(d)) => d as usize,
            _ => 0,
        };
        web_send(WebCmd::Gpu {
            egl_display,
            tx: self.tx.clone(),
        });
    }

    /// The WPE view at the top of a hit-test path, if it takes input, and (x, y) in it.
    #[cfg(wpe)]
    fn web_at(&self, path: &[Tag], x: f32, y: f32) -> Option<(Tag, [f32; 2])> {
        if !self.web_input.on {
            return None;
        }
        let tag = *path.first()?;
        let node = self.scene.nodes.get(&tag)?;
        if node.kind != Kind::WebView || self.web_input.takes.get(&tag) != Some(&true) {
            return None;
        }
        Some((tag, self.web_local(tag, x, y)?))
    }

    #[cfg(wpe)]
    fn web_local(&self, tag: Tag, x: f32, y: f32) -> Option<[f32; 2]> {
        let p = self
            .scene
            .nodes
            .get(&tag)?
            .world
            .invert()?
            .map_point((x, y));
        Some([p.x, p.y])
    }

    /// Give a pointer event to the WPE view under it (or to the one that took the press). A
    /// press also moves the keyboard focus: to that view, or away from the web views. True
    /// when a view took the event: the scene and JS do not see it, as in a browser, where the
    /// page's DOM gets it.
    #[cfg(wpe)]
    fn web_pointer(&mut self, phase: u32, id: u32, x: f32, y: f32, mods: u32) -> bool {
        use crate::platform::{PHASE_CANCEL, PHASE_DOWN, PHASE_LEAVE, PHASE_MOVE, PHASE_UP};
        if !self.web_input.on {
            return false;
        }
        let grabbed = matches!(phase, PHASE_MOVE | PHASE_UP | PHASE_CANCEL)
            .then(|| self.web_input.grabs.get(&id).copied())
            .flatten();
        let target = match grabbed {
            Some(tag) => self.web_local(tag, x, y).map(|p| (tag, p)),
            None if phase == PHASE_LEAVE => None,
            None => {
                let path = paint::hit_test(&self.scene, x, y);
                self.web_at(&path, x, y)
            }
        };
        if phase == PHASE_DOWN {
            let focus = target.map(|(t, _)| t);
            if focus != self.web_input.focus {
                self.web_input.focus = focus;
                web_send(WebCmd::Focus(focus));
            }
        }
        // The view the mouse was over gets a leave when it moves off it (touches do not hover).
        let over = target.map(|(t, _)| t);
        if id == 0 {
            if let Some(left) = self.web_input.hover.filter(|&t| Some(t) != over) {
                web_send(WebCmd::Pointer {
                    tag: left,
                    phase: PHASE_LEAVE,
                    id: 0,
                    x: -1.0,
                    y: -1.0,
                    mods,
                });
            }
            self.web_input.hover = over;
        }
        let Some((tag, [lx, ly])) = target else {
            return false;
        };
        match phase {
            PHASE_DOWN => {
                self.web_input.grabs.insert(id, tag);
                // A press in the page blurs the scene's text input, as a press anywhere else.
                self.inputs
                    .pointer(&mut self.scene, phase, id, [x, y], &[], &mut self.events);
            }
            PHASE_UP | PHASE_CANCEL => {
                self.web_input.grabs.remove(&id);
            }
            _ => {}
        }
        web_send(WebCmd::Pointer {
            tag,
            phase,
            id,
            x: lx,
            y: ly,
            mods,
        });
        true
    }

    /// Give a middle or secondary button press or release to the WPE view under it (a release
    /// to the view that took the press). True when a view took it: the app's `contextmenu`
    /// listeners do not get it, as a page's menu is the page's.
    #[cfg(wpe)]
    fn web_button(&mut self, button: u32, down: bool, x: f32, y: f32, mods: u32) -> bool {
        if !self.web_input.on {
            return false;
        }
        let pressed = if down {
            None
        } else {
            self.web_input.button_grab.take()
        };
        let target = match pressed {
            Some(tag) => self.web_local(tag, x, y).map(|p| (tag, p)),
            None => {
                let path = paint::hit_test(&self.scene, x, y);
                self.web_at(&path, x, y)
            }
        };
        let Some((tag, [lx, ly])) = target else {
            return false;
        };
        if down {
            self.web_input.button_grab = Some(tag);
        }
        web_send(WebCmd::Button {
            tag,
            button,
            down,
            x: lx,
            y: ly,
            mods,
        });
        true
    }

    fn image_event(&mut self, tag: Tag, kind: u32, w: i32, h: i32, msg: String) {
        let s = self.events.string(msg);
        self.events.ops.extend([EV_IMAGE, tag, kind, s]);
        self.events.nums.extend([w as f64, h as f64]);
    }

    /// Drop the cached layers that hold these nodes (theirs and their ancestors'), so a change
    /// redraws only the animated subtrees it is in. `content_gen` drops them all.
    fn invalidate_layers(&mut self, tags: impl IntoIterator<Item = Tag>) {
        if self.layers.is_empty() {
            return;
        }
        for tag in tags {
            let mut up = Some(tag);
            while let Some(t) = up {
                self.layers.remove(&t);
                up = self.scene.nodes.get(&t).and_then(|n| n.parent);
            }
        }
    }

    fn invalidate_kind(&mut self, kind: Kind) {
        if self.layers.is_empty() {
            return;
        }
        let tags: Vec<Tag> = self
            .scene
            .nodes
            .values()
            .filter(|n| n.kind == kind)
            .map(|n| n.tag)
            .collect();
        self.invalidate_layers(tags);
    }

    fn predicted_present(&self, now: Instant) -> Instant {
        match self.last_present {
            Some(last) if now < last + self.interval * 2 => {
                let mut t = last + self.interval;
                while t < now {
                    t += self.interval;
                }
                t
            }
            _ => now + self.interval,
        }
    }

    fn frame(&mut self) {
        let now = Instant::now();
        self.frame_start = now;
        let t_present = self.predicted_present(now);
        let t_ms = self.now_ms(t_present);
        if self.frame_requested {
            self.frame_requested = false;
            if let Some(f) = &self.on_frame {
                f.call(t_ms, ThreadsafeFunctionCallMode::NonBlocking);
            }
        }
        #[cfg(feature = "rive")]
        if self.rives.tick(t_ms, &mut self.events) {
            self.invalidate_kind(Kind::Rive);
            self.scene.paint_dirty = true;
        }
        let lotties = self.lotties.tick(t_ms, &mut self.events);
        if !lotties.is_empty() {
            self.invalidate_layers(lotties);
            self.scene.paint_dirty = true;
        }
        let finished = self.anim.tick(t_ms, &mut self.scene);
        for id in finished {
            self.events.ops.extend([EV_ANIM_FINISHED, id, 1]);
        }
        if self.scene.layout_dirty {
            let t0 = Instant::now();
            let changed = self.scene.layout(&self.fonts);
            self.stats.last_layout_ms = t0.elapsed().as_secs_f64() * 1000.0;
            self.stats.max_layout_ms = self.stats.max_layout_ms.max(self.stats.last_layout_ms);
            self.layout_events(&changed);
            let now_ms = self.now_ms(Instant::now());
            self.scrolls
                .after_layout(&mut self.scene, now_ms, &mut self.events);
            self.invalidate_layers(changed);
        }
        self.scrolls.tick(&mut self.scene, t_ms, &mut self.events);
        if std::mem::take(&mut self.scrolls.moved) {
            // Coarse, as for video: a scroll invalidates every cached layer.
            self.content_gen += 1;
        }
        if self.scene.paint_dirty {
            if self.inputs.follow_caret(&mut self.scene) {
                self.content_gen += 1;
            }
            if let Some(area) = self.inputs.ime_area(&mut self.scene) {
                self.set_ime(area);
            }
        }
        self.videos.set_interval(self.interval);
        let t_video = Instant::now();
        let video_changed = self
            .videos
            .update(self.gpu.as_mut().map(|g| &mut g.gr), &mut self.events);
        self.stats.max_video_ms = self
            .stats
            .max_video_ms
            .max(t_video.elapsed().as_secs_f64() * 1000.0);
        if video_changed {
            self.invalidate_kind(Kind::Video);
            self.scene.paint_dirty = true;
        }
        let paint_needed =
            self.scene.paint_dirty || !self.snapshots.is_empty() || !self.node_shots.is_empty();
        if !paint_needed {
            // Only an onFrame tick: wait for the next vblank slot without presenting.
            self.sleep_until(t_present);
            self.last_present = Some(t_present);
            return;
        }
        self.scene.paint_dirty = false;
        let t0 = Instant::now();
        let gl_frames = match &mut self.gpu {
            Some(g) => {
                let views = self.scene.nodes.values().filter_map(|n| {
                    (n.kind == Kind::GlView && n.style.gl_context != 0)
                        .then_some((n.tag, n.style.gl_context))
                });
                g.webgl.frames(&mut g.gr, views)
            }
            None => HashMap::new(),
        };
        let mut ctx = PaintCtx {
            images: &self.images,
            gl_views: &gl_frames,
            videos: self.videos.images(),
            webs: self.web_frames.images(),
            lotties: &self.lotties,
            #[cfg(feature = "rive")]
            rives: &self.rives,
            svgs: &self.svgs,
            layers: &mut self.layers,
            content_gen: self.content_gen,
            scale: self.scale,
            layer_hits: 0,
            layer_misses: 0,
            input: self.inputs.paint_state(),
        };
        let surface = match (&mut self.gpu, &mut self.raster) {
            (Some(g), _) => &mut g.sk,
            (None, Some(r)) => r,
            _ => return,
        };
        paint::paint_scene(&mut self.scene, surface.canvas(), &mut ctx);
        for (shot, encoding, reply) in self.node_shots.drain(..) {
            let res = node_shot(&mut self.scene, surface, &mut ctx, shot)
                .and_then(|image| encoding.encode(&image));
            let _ = reply.send(res);
        }
        self.stats.layer_hits += ctx.layer_hits as u64;
        self.stats.layer_misses += ctx.layer_misses as u64;
        self.update_page_rects();
        #[cfg(feature = "webview")]
        self.place_webs();
        self.take_snapshots();
        if let Some(g) = &mut self.gpu {
            // A failed submit only drops this frame; the next frame repaints everything.
            let _ = g.gr.flush_and_submit();
            g.webgl.frame_submitted();
        }
        self.videos.frame_done();
        // As a Wayland compositor sends frame callbacks: once the frame that uses the web
        // views' new images is submitted, before the swap waits for vblank, so each page draws
        // its next frame while we wait.
        self.web_frames.presented();
        self.stats.last_paint_ms = t0.elapsed().as_secs_f64() * 1000.0;
        self.stats.max_paint_ms = self.stats.max_paint_ms.max(self.stats.last_paint_ms);
        let t1 = Instant::now();
        match &self.gpu {
            Some(g) => {
                if let Err(e) = g.surface.swap_buffers(&g.context) {
                    eprintln!("[lintel] swap failed: {e}");
                }
                if !g.vsync {
                    self.sleep_until(t_present);
                }
            }
            None => {
                if let (Some(soft), Some(frame)) = (&mut self.soft, &mut self.raster) {
                    if let Err(e) = soft.present(frame) {
                        eprintln!("[lintel] software present: {e}");
                    }
                }
                self.sleep_until(t_present);
            }
        }
        self.stats.last_present_ms = t1.elapsed().as_secs_f64() * 1000.0;
        self.record_present(Instant::now());
    }

    fn sleep_until(&self, t: Instant) {
        let now = Instant::now();
        if t > now {
            std::thread::sleep(t - now);
        }
    }

    fn record_present(&mut self, at: Instant) {
        if self.shared.reset_stats.swap(false, Ordering::Relaxed) {
            self.intervals.clear();
            self.stats = Stats {
                first_present_ms: self.stats.first_present_ms,
                font_init_ms: self.stats.font_init_ms,
                ..Stats::default()
            };
            self.last_present = None;
        }
        if let Some(last) = self.last_present {
            let dt = at.duration_since(last).as_secs_f64() * 1000.0;
            // Only count back-to-back frames: this one started right after the last present.
            // An idle gap, or a wait for the next video sample, is not a missed frame.
            let back_to_back =
                self.frame_start.saturating_duration_since(last) < Duration::from_millis(2);
            if back_to_back && dt < 250.0 {
                let iv = self.interval.as_secs_f64() * 1000.0;
                if dt > iv * 1.5 {
                    self.stats.missed_vblanks += ((dt / iv).round() as u64).saturating_sub(1);
                    if std::env::var_os("LINTEL_TRACE_LONG").is_some() {
                        eprintln!(
                            "TRACE long frame dt={dt:.2} gap={:.2} paint={:.2} swap={:.2} t={:.0}",
                            self.frame_start
                                .saturating_duration_since(last)
                                .as_secs_f64()
                                * 1000.0,
                            self.stats.last_paint_ms,
                            self.stats.last_present_ms,
                            self.now_ms(at)
                        );
                    }
                }
                self.intervals.push_back(dt);
                if self.intervals.len() > 1200 {
                    self.intervals.pop_front();
                }
            }
        }
        self.last_present = Some(at);
        if self.stats.first_present_ms == 0.0 {
            self.stats.first_present_ms = self.now_ms(at);
        }
        self.stats.frames += 1;
        let mut sorted: Vec<f64> = self.intervals.iter().copied().collect();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        // Wayland gives no refresh rate through winit: take the median FIFO swap interval.
        if !self.interval_known && self.gpu.is_some() && sorted.len() >= 30 {
            let median = sorted[sorted.len() / 2].clamp(4.0, 50.0);
            self.interval = Duration::from_secs_f64(median / 1000.0);
        }
        if !sorted.is_empty() {
            let pct = |p: f64| sorted[((sorted.len() - 1) as f64 * p).round() as usize];
            self.stats.p50_ms = pct(0.5);
            self.stats.p99_ms = pct(0.99);
            self.stats.max_ms = *sorted.last().unwrap();
        }
        self.stats.interval_ms = self.interval.as_secs_f64() * 1000.0;
        *self.shared.stats.lock().unwrap() = self.stats.clone();
    }

    fn layout_events(&mut self, changed: &[Tag]) {
        for tag in changed {
            let Some(node) = self.scene.nodes.get_mut(tag) else {
                continue;
            };
            if node.style.on_layout && node.reported_layout != Some(node.layout) {
                node.reported_layout = Some(node.layout);
                self.events.ops.extend([EV_LAYOUT, *tag]);
                self.events.nums.extend(node.layout.map(|v| v as f64));
            }
            if node.kind == Kind::Text && node.style.on_text_layout {
                let lines = text::line_metrics(&self.scene, *tag);
                self.events
                    .ops
                    .extend([EV_TEXT_LAYOUT, *tag, lines.len() as u32]);
                for (m, s) in lines {
                    let i = self.events.string(s);
                    self.events.ops.push(i);
                    self.events.nums.extend(m);
                }
            }
        }
    }

    /// Send each web view the box of its node, when it changed. The view is an OS widget
    /// over the scene: it is not clipped, transformed or blended with it.
    #[cfg(feature = "webview")]
    fn place_webs(&mut self) {
        for (tag, last) in self.webs.iter_mut() {
            let nodes = &self.scene.nodes;
            let placed = nodes.get(tag).map(|node| {
                let r = paint::page_rect(node);
                // An OS view has no opacity: hide it while the node or an ancestor is
                // transparent (e.g. a fade-in that has not started).
                let mut opacity = node.effective_opacity();
                let mut parent = node.parent;
                while let Some(p) = parent.and_then(|t| nodes.get(&t)) {
                    opacity *= p.effective_opacity();
                    parent = p.parent;
                }
                (
                    [r.left, r.top, r.width(), r.height()],
                    r.width() >= 1.0 && r.height() >= 1.0 && opacity > 0.01,
                )
            });
            if let Some(placed) = placed {
                if *last != Some(placed) {
                    *last = Some(placed);
                    let (rect, visible) = placed;
                    web_send(WebCmd::Bounds {
                        tag: *tag,
                        rect,
                        visible,
                        scale: self.scale,
                    });
                }
            }
        }
    }

    fn update_page_rects(&mut self) {
        let mut map = self.shared.layouts.lock().unwrap();
        for node in self.scene.nodes.values() {
            if node.kind == Kind::RawText {
                continue;
            }
            let r = paint::page_rect(node);
            let [x, y, w, h] = node.layout;
            map.insert(
                node.tag,
                [
                    x as f64,
                    y as f64,
                    w as f64,
                    h as f64,
                    r.left as f64,
                    r.top as f64,
                ],
            );
        }
    }

    fn take_snapshots(&mut self) {
        if self.snapshots.is_empty() {
            return;
        }
        let (surface, gr) = match (&mut self.gpu, &mut self.raster) {
            (Some(g), _) => (&mut g.sk, Some(&mut g.gr)),
            (None, Some(r)) => (r, None),
            _ => return,
        };
        let image = surface.image_snapshot();
        // Read back once: each request then scales and encodes on the CPU.
        let image = match gr {
            Some(gr) => image.make_raster_image(gr, None),
            None => image.make_raster_image(None, None),
        };
        for (encoding, reply) in self.snapshots.drain(..) {
            let res = match &image {
                Some(image) => encoding.encode(image),
                None => Err("the frame could not be read".into()),
            };
            let _ = reply.send(res);
        }
    }

    fn flush_events(&mut self) {
        if self.events.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.events);
        if let Some(f) = &self.on_event {
            let args = (
                Uint32Array::new(batch.ops),
                Float64Array::new(batch.nums),
                batch.strings,
            );
            f.call(args, ThreadsafeFunctionCallMode::NonBlocking);
        }
    }

    /// The software path when GL does not start (soft_present.rs).
    fn init_software(&mut self, window: Arc<dyn HostWindow>) {
        let (w, h) = self.phys;
        match crate::soft_present::SoftPresent::new(window, self.phys) {
            Ok(soft) => {
                self.raster = skia_safe::surfaces::raster_n32_premul((w as i32, h as i32));
                self.soft = Some(soft);
                self.scene.paint_dirty = true;
                eprintln!("[lintel] drawing in software");
            }
            Err(e) => eprintln!("[lintel] no software path: {e}"),
        }
    }

    fn init_gpu(&mut self, window: Arc<dyn HostWindow>) -> Result<(), String> {
        let (rdh, rwh) = window.handles()?;
        let display = unsafe { Display::new(rdh, crate::os::gl_display_preference(rwh)) }
            .map_err(|e| e.to_string())?;
        let template = ConfigTemplateBuilder::new()
            .with_alpha_size(8)
            .compatible_with_native_window(rwh)
            .build();
        let config = unsafe { display.find_configs(template) }
            .map_err(|e| e.to_string())?
            .min_by_key(|c| c.num_samples())
            .ok_or("no GL config")?;
        let attrs = ContextAttributesBuilder::new().build(Some(rwh));
        let gles = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(None))
            .build(Some(rwh));
        // Desktop GL first, GLES where there is none. LINTEL_GLES=1 asks for GLES
        // first, to check the GLES path (ARM boards) on a desktop.
        let (first, second) = if std::env::var_os("LINTEL_GLES").is_some() {
            (&gles, &attrs)
        } else {
            (&attrs, &gles)
        };
        let not_current = unsafe { display.create_context(&config, first) }
            .or_else(|_| unsafe { display.create_context(&config, second) })
            .map_err(|e| e.to_string())?;
        let (width, height) = window.inner_size();
        let sattrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(
            rwh,
            NonZeroU32::new(width.max(1)).unwrap(),
            NonZeroU32::new(height.max(1)).unwrap(),
        );
        let surface = unsafe { display.create_window_surface(&config, &sattrs) }
            .map_err(|e| e.to_string())?;
        let context = not_current
            .make_current(&surface)
            .map_err(|e| e.to_string())?;
        // FIFO present: swap_buffers paces the loop to vblank (§7). A driver without swap
        // control (Windows' own GDI OpenGL) still draws; the frame timer paces it then.
        let vsync = match surface
            .set_swap_interval(&context, SwapInterval::Wait(NonZeroU32::new(1).unwrap()))
        {
            Ok(()) => true,
            Err(e) => {
                eprintln!("[lintel] no vsync: {e}");
                false
            }
        };

        let interface = gpu::gl::Interface::new_load_with(|name| {
            if name == "eglGetCurrentDisplay" {
                return std::ptr::null();
            }
            display.get_proc_address(CString::new(name).unwrap().as_c_str())
        })
        .ok_or("GL interface")?;
        let gr = gpu::direct_contexts::make_gl(interface, None).ok_or("GrDirectContext")?;
        self.videos.attach_gpu(&display);
        #[cfg(wpe)]
        self.web_frames.attach_gpu(&display);
        crate::webgl::publish_share(&display, &config, &context, rwh);
        let webgl = crate::webgl::RenderGl::new(&display);
        let get_integerv: extern "C" fn(u32, *mut i32) =
            unsafe { std::mem::transmute(display.get_proc_address(c"glGetIntegerv")) };
        let mut fboid = 0i32;
        get_integerv(0x8CA6, &mut fboid); // GL_FRAMEBUFFER_BINDING
        let fb_info = gpu::gl::FramebufferInfo {
            fboid: fboid as u32,
            format: gpu::gl::Format::RGBA8.into(),
            ..Default::default()
        };
        if let Some(m) = window.refresh_millihertz() {
            self.interval = Duration::from_secs_f64(1000.0 / m as f64);
            self.interval_known = true;
        }
        let samples = config.num_samples() as usize;
        let stencil = config.stencil_size() as usize;
        let mut gr = gr;
        let sk = make_window_surface(
            &mut gr,
            fb_info,
            (width as i32, height as i32),
            samples,
            stencil,
        )
        .ok_or("Skia surface")?;
        self.phys = (width.max(1), height.max(1));
        self.gpu = Some(Gpu {
            window,
            _display: display,
            surface,
            context,
            gr,
            sk,
            fb_info,
            samples,
            stencil,
            webgl,
            vsync,
        });
        self.scene.paint_dirty = true;
        Ok(())
    }

    fn resize_surface(&mut self) {
        let (w, h) = self.phys;
        match (&mut self.gpu, &mut self.raster) {
            (Some(g), _) => {
                g.surface.resize(
                    &g.context,
                    NonZeroU32::new(w).unwrap(),
                    NonZeroU32::new(h).unwrap(),
                );
                if let Some(sk) = make_window_surface(
                    &mut g.gr,
                    g.fb_info,
                    (w as i32, h as i32),
                    g.samples,
                    g.stencil,
                ) {
                    g.sk = sk;
                }
            }
            (None, Some(r)) => {
                if let Some(s) = skia_safe::surfaces::raster_n32_premul((w as i32, h as i32)) {
                    *r = s;
                }
                if let Some(soft) = &mut self.soft {
                    soft.resize((w, h));
                }
            }
            _ => {}
        }
        let _ = &self.tx;
    }
}

fn make_window_surface(
    gr: &mut gpu::DirectContext,
    fb_info: gpu::gl::FramebufferInfo,
    size: (i32, i32),
    samples: usize,
    stencil: usize,
) -> Option<Surface> {
    let target = gpu::backend_render_targets::make_gl(size, samples, stencil, fb_info);
    gpu::surfaces::wrap_backend_render_target(
        gr,
        &target,
        gpu::SurfaceOrigin::BottomLeft,
        ColorType::RGBA8888,
        None,
        None,
    )
}

/// Send a command to the web views on the platform thread. Without a platform loop (the
/// offscreen backend) there are no views: the command is dropped.
#[cfg(feature = "webview")]
pub(crate) fn web_send(cmd: WebCmd) {
    let _ = crate::platform::send(crate::platform::UserEvent::Web(cmd), Duration::ZERO);
}

/// The X keysym of a web key name or of the text it types (for keys that reach the render
/// thread: `injectKey`).
#[cfg(wpe)]
fn keysym(key: &str, text: &str) -> Option<u32> {
    let named = match key {
        "Enter" => 0xff0d,
        "Backspace" => 0xff08,
        "Tab" => 0xff09,
        "Escape" => 0xff1b,
        "Delete" => 0xffff,
        "Home" => 0xff50,
        "End" => 0xff57,
        "ArrowLeft" => 0xff51,
        "ArrowUp" => 0xff52,
        "ArrowRight" => 0xff53,
        "ArrowDown" => 0xff54,
        "PageUp" => 0xff55,
        "PageDown" => 0xff56,
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        // Latin-1 keysyms are the code points; others are 0x0100_0000 + the code point.
        (Some(c), None) if (c as u32) < 0x100 => Some(c as u32),
        (Some(c), None) => Some(0x0100_0000 | c as u32),
        _ => None,
    }
}

/// Which WPE web view takes the pointer and the keys (render.rs `web_pointer`).
#[cfg(wpe)]
#[derive(Default)]
struct WebInput {
    /// The GPU is known (`webs_ready`).
    gpu_known: bool,
    /// The views are WPE's and were told the GPU (`wpe_gpu`): they take input from the scene.
    on: bool,
    /// Per view: it takes pointer input (`webConfig.input`).
    takes: HashMap<Tag, bool>,
    /// Per pointer (0 the mouse, 1 and up touches): the view its press went to, which gets its
    /// moves and its release, also outside it.
    grabs: HashMap<u32, Tag>,
    /// The view a middle or secondary button press went to: it gets the release.
    button_grab: Option<Tag>,
    /// The view the pointer is over: it gets a leave when the pointer moves off it.
    hover: Option<Tag>,
    /// The view that has the keyboard focus.
    focus: Option<Tag>,
}

#[cfg(wpe)]
impl WebInput {
    fn remove(&mut self, tag: Tag) {
        self.takes.remove(&tag);
        self.grabs.retain(|_, t| *t != tag);
        for t in [&mut self.button_grab, &mut self.hover] {
            if *t == Some(tag) {
                *t = None;
            }
        }
        if self.focus == Some(tag) {
            self.focus = None;
        }
    }
}

/// Paint one node's subtree into a surface like the window's, and read it back.
fn node_shot(
    scene: &mut crate::scene::Scene,
    window: &mut skia_safe::Surface,
    ctx: &mut paint::PaintCtx,
    shot: NodeShot,
) -> Result<skia_safe::Image, String> {
    let node = scene
        .nodes
        .get(&shot.tag)
        .ok_or_else(|| format!("no view {}", shot.tag))?;
    let [_, _, w, h] = node.layout;
    if w <= 0.0 || h <= 0.0 {
        return Err("the view has no size".into());
    }
    let (out_w, out_h) = match shot.size {
        Some((ow, oh)) if ow > 0.0 && oh > 0.0 => (ow, oh),
        Some((ow, _)) if ow > 0.0 => (ow, h * ow / w),
        Some((_, oh)) if oh > 0.0 => (w * oh / h, oh),
        _ => (w, h),
    };
    let px = |v: f32| ((v * ctx.scale).round() as i32).max(1);
    let info = skia_safe::ImageInfo::new_n32_premul((px(out_w), px(out_h)), None);
    let mut surface = window
        .new_surface(&info)
        .ok_or("no surface for the picture")?;
    let canvas = surface.canvas();
    canvas.clear(shot.background.unwrap_or(skia_safe::Color::TRANSPARENT));
    canvas.scale((ctx.scale * out_w / w, ctx.scale * out_h / h));
    paint::paint_alone(scene, shot.tag, canvas, ctx);
    let row_bytes = info.min_row_bytes();
    let mut pixels = vec![0u8; row_bytes * info.height() as usize];
    if !surface.read_pixels(&info, &mut pixels, row_bytes, (0, 0)) {
        return Err("the picture could not be read".into());
    }
    skia_safe::images::raster_from_data(&info, skia_safe::Data::new_copy(&pixels), row_bytes)
        .ok_or_else(|| "the picture could not be made".into())
}
