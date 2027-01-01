//! napi entry points of the native host (§3.1). One root per process.

mod anim;
#[cfg(feature = "video")]
mod camera;
mod clipboard;
mod crash;
mod dialog;
mod image;
mod lottie;
mod lottie_changes;
mod os;
mod pack;
mod paint;
mod permissions;
mod platform;
mod render;
#[cfg(feature = "rive")]
mod rive;
#[cfg(feature = "webrtc")]
mod rtc;
mod scene;
mod scroll;
mod serial;
mod soft_present;
#[cfg(feature = "video")]
mod sound;
mod svg;
mod text;
mod text_input;
mod video;
#[cfg(feature = "video")]
mod video_dmabuf;
#[cfg(feature = "video")]
mod video_gst;
mod web_frames;
mod webgl;
#[cfg(feature = "webview")]
mod webview;
mod window;
mod yoga;

pub mod schema {
    include!(concat!(env!("OUT_DIR"), "/schema.rs"));
}

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Sender};
use napi::bindgen_prelude::{Float64Array, Uint32Array};
use napi::{Error, Result};
use napi_derive::napi;

use anim::{Channel, Easing, Keyframe, Spec};
use render::{Backend, Msg, Renderer, Shared};
use scene::{decode_transform, Transaction};

struct Host {
    tx: Sender<Msg>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    has_window: bool,
    origin: Instant,
}

static HOST: Mutex<Option<Host>> = Mutex::new(None);
static SEQ: AtomicU32 = AtomicU32::new(0);
/// Fonts registered before createRoot; the new render thread gets them first.
static PENDING_FONTS: Mutex<Vec<(String, Vec<u8>, bool)>> = Mutex::new(Vec::new());

fn with_host<T>(f: impl FnOnce(&Host) -> T) -> Result<T> {
    let guard = HOST.lock().unwrap();
    let host = guard
        .as_ref()
        .ok_or_else(|| Error::from_reason("no root: call createRoot first"))?;
    Ok(f(host))
}

pub(crate) fn send(msg: Msg) -> Result<()> {
    with_host(|h| {
        h.tx.send(msg)
            .map_err(|_| Error::from_reason("render thread is gone"))
    })?
}

#[napi(object)]
pub struct RootOptions {
    pub width: f64,
    pub height: f64,
    pub title: Option<String>,
    pub fullscreen: Option<bool>,
    /// The window's place on the screen (logical px; not on Wayland), and whether it opens
    /// maximized.
    pub x: Option<i32>,
    pub y: Option<i32>,
    /// Drop x and y when the window would not be wholly on one screen: a saved place on a screen
    /// that is gone (as electron-window-state). The window is then centred.
    pub keep_on_screen: Option<bool>,
    pub maximized: Option<bool>,
    /// A title bar and borders from the system (default true; Electron's `frame`).
    pub frame: Option<bool>,
    /// 'winit' (a window) or 'offscreen' (raster, timer-paced; for tests). There is no 'kms' backend yet.
    pub backend: String,
    pub scale_factor: Option<f64>,
}

/// Run the platform loop on the process main thread (§2). Blocks until the app thread ends;
/// returns its exit code. Call it from the main module (`startApp`), not from the app thread.
#[napi]
pub fn run_platform() -> i32 {
    platform::run()
}

/// The app thread is ending with `code`: release the main thread.
#[napi]
pub fn app_exit(code: i32) {
    // The render thread stops while the window and its display are still there: the loop
    // closes them as it ends, and a frame drawn after that corrupts memory.
    stop_root();
    platform::request_exit(code);
}

/// After `runPlatform`: whether the app thread ended without reporting its exit (a crash, such as
/// running out of memory), not by `appExit`.
#[napi]
pub fn app_thread_crashed() -> bool {
    platform::app_thread_crashed()
}

/// Mark the calling Node environment as the app thread. When it is torn down without calling
/// `appExit` (a crash), the platform loop ends with code 1.
#[napi]
pub fn bind_app_thread(env: napi::Env) -> Result<()> {
    env.add_env_cleanup_hook((), |_| {
        stop_root();
        platform::app_thread_gone()
    })?;
    Ok(())
}

#[napi]
pub fn create_root(options: RootOptions) -> Result<u32> {
    let mut guard = HOST.lock().unwrap();
    if guard.is_some() {
        return Err(Error::from_reason("only one root per process is supported"));
    }
    let backend = match options.backend.as_str() {
        "winit" => Backend::Window,
        "offscreen" => Backend::Offscreen,
        other => {
            return Err(Error::from_reason(format!(
                "backend '{other}' is not supported"
            )))
        }
    };
    let (tx, rx) = unbounded();
    for (family, data, replace) in PENDING_FONTS.lock().unwrap().drain(..) {
        let _ = tx.send(Msg::RegisterFont {
            family,
            data,
            replace,
        });
    }
    let shared = Arc::new(Shared::default());
    let origin = Instant::now();
    let scale = options.scale_factor.unwrap_or(1.0) as f32;
    let has_window = matches!(backend, Backend::Window);
    if has_window {
        platform::send(
            platform::UserEvent::CreateWindow(
                platform::WindowOptions {
                    width: options.width,
                    height: options.height,
                    title: options.title.unwrap_or_else(|| "Lintel".into()),
                    fullscreen: options.fullscreen.unwrap_or(false),
                    position: options.x.zip(options.y),
                    keep_on_screen: options.keep_on_screen.unwrap_or(false),
                    maximized: options.maximized.unwrap_or(false),
                    decorations: options.frame.unwrap_or(true),
                },
                tx.clone(),
            ),
            Duration::from_secs(5),
        )
        .map_err(Error::from_reason)?;
    }
    let (rtx, rshared) = (tx.clone(), shared.clone());
    let (width, height) = (options.width as f32, options.height as f32);
    // Skia and Yoga objects are not Send: build the renderer on its own thread.
    let thread = std::thread::Builder::new()
        .name("lintel-render".into())
        .spawn(move || Renderer::new(rx, rtx, rshared, backend, origin, width, height, scale).run())
        .map_err(|e| Error::from_reason(e.to_string()))?;
    *guard = Some(Host {
        tx,
        shared,
        thread: Some(thread),
        has_window,
        origin,
    });
    Ok(1)
}

fn transaction(ops: Uint32Array, nums: Float64Array, strings: Vec<String>) -> Transaction {
    Transaction {
        seq: SEQ.fetch_add(1, Ordering::Relaxed) + 1,
        ops: ops.to_vec(),
        nums: nums.to_vec(),
        strings,
    }
}

/// Queue one React commit. Never blocks on rendering. Returns the sequence number.
#[napi]
pub fn commit(
    _root: u32,
    ops: Uint32Array,
    nums: Float64Array,
    strings: Vec<String>,
) -> Result<u32> {
    let tx = transaction(ops, nums, strings);
    let seq = tx.seq;
    send(Msg::Tx(tx))?;
    Ok(seq)
}

/// A direct update outside React (setNativeProps, JS-driven Animated). Same encoding as commit.
#[napi]
pub fn set_props(ops: Uint32Array, nums: Float64Array, strings: Vec<String>) -> Result<u32> {
    commit(1, ops, nums, strings)
}

/// Register the font file at `path` under `family` (all faces in it). With `replace`, it takes
/// the place of the family's earlier faces. Fails when the file cannot be read; a file without a
/// usable face is reported on stderr by the render thread.
#[napi]
pub fn register_font(family: String, path: String, replace: Option<bool>) -> Result<()> {
    let data = std::fs::read(&path)
        .map_err(|e| Error::from_reason(format!("registerFont: cannot read {path}: {e}")))?;
    queue_font(family, data, replace.unwrap_or(false))
}

/// registerFont with the file's bytes (a `data:` URI or a download).
#[napi]
pub fn register_font_data(
    family: String,
    data: napi::bindgen_prelude::Buffer,
    replace: Option<bool>,
) -> Result<()> {
    queue_font(family, data.to_vec(), replace.unwrap_or(false))
}

fn queue_font(family: String, data: Vec<u8>, replace: bool) -> Result<()> {
    // Same lock order as create_root (HOST, then PENDING_FONTS), which drains the queue while it
    // holds HOST: a font is either queued before the drain or sent to the new render thread.
    let host = HOST.lock().unwrap();
    match host.as_ref() {
        Some(h) => {
            h.tx.send(Msg::RegisterFont {
                family,
                data,
                replace,
            })
            .map_err(|_| Error::from_reason("render thread is gone"))
        }
        None => {
            PENDING_FONTS.lock().unwrap().push((family, data, replace));
            Ok(())
        }
    }
}

#[napi]
pub fn command(
    tag: u32,
    name: String,
    args: Option<Float64Array>,
    strings: Option<Vec<String>>,
) -> Result<()> {
    send(Msg::Command {
        tag,
        name,
        args: args.map(|a| a.to_vec()).unwrap_or_default(),
        strs: strings.unwrap_or_default(),
    })
}

#[napi(object)]
pub struct Measurement {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub page_x: f64,
    pub page_y: f64,
}

/// Synchronous read of the last layout snapshot.
#[napi]
pub fn measure(tag: u32) -> Result<Option<Measurement>> {
    with_host(|h| {
        h.shared
            .layouts
            .lock()
            .unwrap()
            .get(&tag)
            .map(|v| Measurement {
                x: v[0],
                y: v[1],
                width: v[2],
                height: v[3],
                page_x: v[4],
                page_y: v[5],
            })
    })
}

#[napi]
pub fn set_event_handler(handler: Option<render::EventFn>) -> Result<()> {
    send(Msg::SetEvents(handler))
}

/// Called once per requested frame with the predicted present time (ms since host start).
#[napi]
pub fn on_frame(callback: Option<render::FrameFn>) -> Result<()> {
    send(Msg::SetOnFrame(callback))
}

/// Ask for one onFrame call at the next vblank (requestAnimationFrame).
#[napi]
pub fn request_frame() -> Result<()> {
    send(Msg::RequestFrame)
}

/// Inject a pointer event in logical px, as the platform thread sends it. For tests and the
/// offscreen backend. Phases: 1 down, 2 move, 3 up, 4 cancel. `mods`: the modifier keys held
/// (1 Shift, 2 Control, 4 Alt, 8 Meta).
#[napi]
pub fn inject_pointer(
    phase: u32,
    x: f64,
    y: f64,
    id: Option<u32>,
    mods: Option<u32>,
) -> Result<()> {
    send(Msg::Pointer {
        phase,
        id: id.unwrap_or(0),
        x: x as f32,
        y: y as f32,
        mods: mods.unwrap_or(0),
    })
}

/// Inject a middle (2) or secondary (3) mouse button down or up at (x, y) in logical px, as the
/// platform thread sends it. For tests and the offscreen backend.
#[napi]
pub fn inject_mouse_button(
    button: u32,
    down: bool,
    x: f64,
    y: f64,
    mods: Option<u32>,
) -> Result<()> {
    send(Msg::MouseButton {
        button,
        down,
        x: x as f32,
        y: y as f32,
        mods: mods.unwrap_or(0),
    })
}

/// Inject a wheel event at (x, y) in logical px, as the platform thread sends it. For tests and
/// the offscreen backend. Positive deltas scroll the content up or left (the offset grows);
/// `lines` counts in mouse wheel lines instead of px.
#[napi]
pub fn inject_wheel(
    x: f64,
    y: f64,
    dx: f64,
    dy: f64,
    lines: Option<bool>,
    mods: Option<u32>,
) -> Result<()> {
    send(Msg::Wheel {
        x: x as f32,
        y: y as f32,
        dx: dx as f32,
        dy: dy as f32,
        lines: lines.unwrap_or(false),
        mods: mods.unwrap_or(0),
    })
}

/// Inject a key press for tests (as the window sends it): web key name, the text it types,
/// and modifier bits (1 shift, 2 ctrl, 4 alt, 8 meta, 16 the shortcut key).
#[napi]
pub fn inject_key(key: String, text: Option<String>, mods: Option<u32>) -> Result<()> {
    send(Msg::Key {
        key,
        text: text.unwrap_or_default(),
        mods: mods.unwrap_or(0),
    })
}

/// Inject an IME event for tests: `preedit` (with the caret as a byte offset) or `commit`.
#[napi]
pub fn inject_ime(kind: String, text: String, cursor: Option<u32>) -> Result<()> {
    let ime = match kind.as_str() {
        "preedit" => text_input::Ime::Preedit(text, cursor.map(|c| c as usize)),
        "commit" => text_input::Ime::Commit(text),
        _ => return Err(Error::from_reason(format!("unknown IME event '{kind}'"))),
    };
    // A page field in a web view that takes the input method gets it, as from the window's.
    #[cfg(wpe)]
    if webview::wpe_ime::active() {
        render::web_send(webview::WebCmd::Ime(ime));
        return Ok(());
    }
    send(Msg::Ime(ime))
}

/// The text on the system clipboard, or null when it holds none.
#[napi]
pub fn clipboard_get_text() -> Result<Option<String>> {
    clipboard::get_text().map_err(Error::from_reason)
}

/// Put text on the system clipboard.
#[napi]
pub fn clipboard_set_text(text: String) -> Result<()> {
    clipboard::set_text(text).map_err(Error::from_reason)
}

/// A camera (camera.rs).
#[napi(object)]
pub struct CameraDevice {
    pub id: String,
    pub name: String,
}

/// The cameras that GStreamer finds, or only the fake camera of Chromium's fake-device switches
/// (camera.rs). Empty
/// without the video feature.
#[napi]
pub fn camera_devices() -> Vec<CameraDevice> {
    #[cfg(feature = "video")]
    return camera::devices()
        .into_iter()
        .map(|d| CameraDevice {
            id: d.id,
            name: d.name,
        })
        .collect();
    #[cfg(not(feature = "video"))]
    Vec::new()
}

#[napi(object)]
pub struct CameraPhoto {
    pub width: u32,
    pub height: u32,
    pub path: String,
    pub uri: String,
    pub base64: Option<String>,
}

#[napi(object)]
pub struct CameraCode {
    pub r#type: String,
    pub data: String,
    pub raw_data: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[cfg_attr(not(feature = "video"), allow(dead_code))]
pub struct PhotoTask {
    tag: u32,
    quality: f64,
    base64: bool,
}

impl napi::Task for PhotoTask {
    type Output = CameraPhoto;
    type JsValue = CameraPhoto;

    fn compute(&mut self) -> Result<CameraPhoto> {
        #[cfg(feature = "video")]
        return camera::photo(self.tag, self.quality, self.base64)
            .map(|p| CameraPhoto {
                width: p.width,
                height: p.height,
                path: p.path,
                uri: p.uri,
                base64: p.base64,
            })
            .map_err(Error::from_reason);
        #[cfg(not(feature = "video"))]
        Err(Error::from_reason("built without the video feature"))
    }

    fn resolve(&mut self, _env: napi::Env, output: CameraPhoto) -> Result<CameraPhoto> {
        Ok(output)
    }
}

/// Take a photo from a camera node: the newest frame as a JPEG file (`quality` 0 to 1). Runs off
/// the JS and render threads.
#[napi]
pub fn camera_take_photo(
    tag: u32,
    quality: f64,
    base64: bool,
) -> napi::bindgen_prelude::AsyncTask<PhotoTask> {
    napi::bindgen_prelude::AsyncTask::new(PhotoTask {
        tag,
        quality,
        base64,
    })
}

#[cfg_attr(not(feature = "video"), allow(dead_code))]
pub struct ScanTask {
    tag: u32,
}

impl napi::Task for ScanTask {
    type Output = Vec<CameraCode>;
    type JsValue = Vec<CameraCode>;

    fn compute(&mut self) -> Result<Vec<CameraCode>> {
        #[cfg(feature = "video")]
        return camera::scan(self.tag)
            .map(|codes| {
                codes
                    .into_iter()
                    .map(|c| CameraCode {
                        r#type: c.kind,
                        data: c.data,
                        raw_data: c.raw_hex,
                        x: c.bounds[0],
                        y: c.bounds[1],
                        width: c.bounds[2],
                        height: c.bounds[3],
                    })
                    .collect()
            })
            .map_err(Error::from_reason);
        #[cfg(not(feature = "video"))]
        Err(Error::from_reason("built without the video feature"))
    }

    fn resolve(&mut self, _env: napi::Env, output: Vec<CameraCode>) -> Result<Vec<CameraCode>> {
        Ok(output)
    }
}

/// Read the barcodes in the newest frame of a camera node. Runs off the JS and render threads.
#[napi]
pub fn camera_scan(tag: u32) -> napi::bindgen_prelude::AsyncTask<ScanTask> {
    napi::bindgen_prelude::AsyncTask::new(ScanTask { tag })
}

/// Host clock (ms since createRoot), the time base of onFrame.
#[napi]
pub fn now_ms() -> Result<f64> {
    with_host(|h| h.origin.elapsed().as_secs_f64() * 1000.0)
}

/// Animation API (§5). Specs come as one Float64Array to keep the boundary cheap:
/// [specCount, then per spec: channel (0 transform, 1 opacity), easing (0 linear, 1 bezier),
///  p1, p2, p3, p4, duration, delay, iterations (-1 = Infinity), keyframeCount, fillBackwards (0/1),
///  then per keyframe: offset, value] where a transform value is `count, (kind, value)...`.
#[napi]
pub fn animation_start(id: u32, tag: u32, data: Float64Array) -> Result<()> {
    let specs = decode_specs(&data).ok_or_else(|| Error::from_reason("bad animation specs"))?;
    send(Msg::AnimStart { id, tag, specs })
}

#[napi]
pub fn animation_stop(id: u32) -> Result<()> {
    send(Msg::AnimStop(id))
}

#[napi]
pub fn animation_apply_end(id: u32) -> Result<()> {
    send(Msg::AnimApplyEnd(id))
}

fn decode_specs(d: &[f64]) -> Option<Vec<Spec>> {
    let mut specs = Vec::new();
    let count = *d.first()? as usize;
    let mut i = 1;
    for _ in 0..count {
        let h = d.get(i..i + 11)?;
        let channel = if h[0] == 0.0 {
            Channel::Transform
        } else {
            Channel::Opacity
        };
        let easing = if h[1] == 0.0 {
            Easing::Linear
        } else {
            Easing::CubicBezier([h[2] as f32, h[3] as f32, h[4] as f32, h[5] as f32])
        };
        let (duration, delay) = (h[6], h[7]);
        let iterations = if h[8] < 0.0 { f64::INFINITY } else { h[8] };
        let kf_count = h[9] as usize;
        let fill_backwards = h[10] != 0.0;
        i += 11;
        let mut keyframes = Vec::with_capacity(kf_count);
        for _ in 0..kf_count {
            let offset = *d.get(i)? as f32;
            i += 1;
            match channel {
                Channel::Opacity => {
                    keyframes.push(Keyframe {
                        offset,
                        transform: None,
                        opacity: Some(*d.get(i)? as f32),
                    });
                    i += 1;
                }
                Channel::Transform => {
                    let n = *d.get(i)? as usize;
                    d.get(i + 2 * n)?;
                    keyframes.push(Keyframe {
                        offset,
                        transform: Some(decode_transform(d, i)),
                        opacity: None,
                    });
                    i += 1 + 2 * n;
                }
            }
        }
        specs.push(Spec {
            channel,
            keyframes,
            easing,
            duration,
            delay,
            iterations,
            fill_backwards,
        });
    }
    Some(specs)
}

#[napi(object)]
pub struct FrameStats {
    pub frames: f64,
    pub missed_vblanks: f64,
    pub p50_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub interval_ms: f64,
    pub last_apply_ms: f64,
    pub last_layout_ms: f64,
    pub last_paint_ms: f64,
    pub max_apply_ms: f64,
    pub max_layout_ms: f64,
    pub max_paint_ms: f64,
    pub max_video_ms: f64,
    pub last_present_ms: f64,
    pub layer_hits: f64,
    pub layer_misses: f64,
    pub first_present_ms: f64,
    pub font_init_ms: f64,
}

#[napi]
pub fn stats(reset: Option<bool>) -> Result<FrameStats> {
    with_host(|h| {
        let s = h.shared.stats.lock().unwrap().clone();
        if reset == Some(true) {
            h.shared.reset_stats.store(true, Ordering::Relaxed);
        }
        FrameStats {
            frames: s.frames as f64,
            missed_vblanks: s.missed_vblanks as f64,
            p50_ms: s.p50_ms,
            p99_ms: s.p99_ms,
            max_ms: s.max_ms,
            interval_ms: s.interval_ms,
            last_apply_ms: s.last_apply_ms,
            last_layout_ms: s.last_layout_ms,
            last_paint_ms: s.last_paint_ms,
            max_apply_ms: s.max_apply_ms,
            max_layout_ms: s.max_layout_ms,
            max_paint_ms: s.max_paint_ms,
            max_video_ms: s.max_video_ms,
            last_present_ms: s.last_present_ms,
            layer_hits: s.layer_hits as f64,
            layer_misses: s.layer_misses as f64,
            first_present_ms: s.first_present_ms,
            font_init_ms: s.font_init_ms,
        }
    })
}

/// The next painted frame, encoded. Blocks the calling thread until it is painted (max 5 s).
fn encoded_frame(
    encoding: render::SnapshotEncoding,
    node: Option<render::NodeShot>,
) -> Result<Vec<u8>> {
    let (reply, rx) = crossbeam_channel::bounded(1);
    send(Msg::Snapshot {
        encoding,
        node,
        reply,
    })?;
    rx.recv_timeout(Duration::from_secs(5))
        .map_err(|_| Error::from_reason("snapshot timed out"))?
        .map_err(Error::from_reason)
}

/// Debug: write the next painted frame to a PNG file. Blocks until written (max 5 s).
#[napi]
pub fn snapshot(path: String) -> Result<()> {
    let png = encoded_frame(
        render::SnapshotEncoding {
            jpeg: false,
            quality: 100,
            scale: 1.0,
        },
        None,
    )?;
    std::fs::write(&path, png).map_err(|e| Error::from_reason(format!("{path}: {e}")))
}

#[napi(object)]
pub struct CaptureNodeOptions {
    /// 'png' (the default) or 'jpeg'.
    pub format: Option<String>,
    /// JPEG quality, 0–100 (default 90).
    pub quality: Option<u32>,
    /// Picture size in logical px (pixels: times the window scale); one of them keeps the
    /// aspect ratio. Default: the view's size.
    pub width: Option<f64>,
    pub height: Option<f64>,
    /// 0xRRGGBBAA under the view (default transparent).
    pub background_color: Option<u32>,
}

pub struct CaptureNodeTask(render::SnapshotEncoding, render::NodeShot);

impl napi::Task for CaptureNodeTask {
    type Output = Vec<u8>;
    type JsValue = napi::bindgen_prelude::Buffer;

    fn compute(&mut self) -> Result<Vec<u8>> {
        encoded_frame(self.0, Some(self.1))
    }

    fn resolve(&mut self, _env: napi::Env, output: Vec<u8>) -> Result<Self::JsValue> {
        Ok(output.into())
    }
}

/// A picture of one view and its children alone, painted with the next frame (a Promise of the
/// encoded image): react-native-view-shot's `captureRef`.
#[napi]
pub fn capture_node(
    tag: u32,
    options: Option<CaptureNodeOptions>,
) -> Result<napi::bindgen_prelude::AsyncTask<CaptureNodeTask>> {
    let o = options.unwrap_or(CaptureNodeOptions {
        format: None,
        quality: None,
        width: None,
        height: None,
        background_color: None,
    });
    let jpeg = match o.format.as_deref() {
        None | Some("png") => false,
        Some("jpeg" | "jpg") => true,
        Some(other) => return Err(Error::from_reason(format!("unknown format: {other}"))),
    };
    let size = match (o.width, o.height) {
        (None, None) => None,
        (w, h) => Some((w.unwrap_or(0.0) as f32, h.unwrap_or(0.0) as f32)),
    };
    let background = o.background_color.map(|c| {
        skia_safe::Color::from_argb(c as u8, (c >> 24) as u8, (c >> 16) as u8, (c >> 8) as u8)
    });
    Ok(napi::bindgen_prelude::AsyncTask::new(CaptureNodeTask(
        render::SnapshotEncoding {
            jpeg,
            quality: o.quality.unwrap_or(90),
            scale: 1.0,
        },
        render::NodeShot {
            tag,
            size,
            background,
        },
    )))
}

#[napi(object)]
pub struct ScreenshotOptions {
    /// 'jpeg' (the default) or 'png'.
    pub format: Option<String>,
    /// JPEG quality, 0–100 (default 80).
    pub quality: Option<u32>,
    /// Size factor, up to 1 (default 1).
    pub scale: Option<f64>,
}

pub struct ScreenshotTask(render::SnapshotEncoding);

impl napi::Task for ScreenshotTask {
    type Output = Vec<u8>;
    type JsValue = napi::bindgen_prelude::Buffer;

    fn compute(&mut self) -> Result<Vec<u8>> {
        encoded_frame(self.0, None)
    }

    fn resolve(&mut self, _env: napi::Env, output: Vec<u8>) -> Result<Self::JsValue> {
        Ok(output.into())
    }
}

/// The next painted frame of the window as an encoded image (a Promise of a Buffer). It is the
/// scene as painted, without the OS web views over it.
#[napi]
pub fn screenshot(
    options: Option<ScreenshotOptions>,
) -> Result<napi::bindgen_prelude::AsyncTask<ScreenshotTask>> {
    let o = options.unwrap_or(ScreenshotOptions {
        format: None,
        quality: None,
        scale: None,
    });
    let jpeg = match o.format.as_deref() {
        None | Some("jpeg" | "jpg") => true,
        Some("png") => false,
        Some(other) => return Err(Error::from_reason(format!("unknown format: {other}"))),
    };
    Ok(napi::bindgen_prelude::AsyncTask::new(ScreenshotTask(
        render::SnapshotEncoding {
            jpeg,
            quality: o.quality.unwrap_or(80),
            scale: o.scale.unwrap_or(1.0) as f32,
        },
    )))
}

/// Full screen on or off (`on` omitted: toggle). Gives the new state.
#[napi]
pub fn set_fullscreen(on: Option<bool>) -> Result<bool> {
    platform::set_fullscreen(on).map_err(Error::from_reason)
}

#[napi(object)]
pub struct WindowState {
    /// Size and place (logical px) when neither maximized nor full screen. No place on Wayland.
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: f64,
    pub height: f64,
    pub maximized: bool,
    pub fullscreen: bool,
}

/// The window's state, to open it the same way next time (as electron-window-state). Width 0:
/// no window yet.
#[napi]
pub fn window_state() -> WindowState {
    let g = *platform::GEOMETRY.lock().unwrap();
    WindowState {
        x: g.position.map(|p| p.0),
        y: g.position.map(|p| p.1),
        width: g.size.0,
        height: g.size.1,
        maximized: g.maximized,
        fullscreen: g.fullscreen,
    }
}

/// Move the window with the pointer while the mouse button that is down stays down (a window
/// without a frame: the app's own drag area).
#[napi]
pub fn start_window_drag() -> Result<()> {
    platform::start_window_drag().map_err(Error::from_reason)
}

#[napi(object)]
pub struct DialogFilter {
    pub name: String,
    /// Extensions with no dot; `*` is every file.
    pub extensions: Vec<String>,
}

#[napi(object)]
pub struct OpenDialogOptions {
    pub title: Option<String>,
    /// Pick folders in place of files.
    pub directory: Option<bool>,
    pub multiple: Option<bool>,
    /// A save dialog: one file name to save to (it may not exist yet).
    pub save: Option<bool>,
    /// The folder to open in, or a file to select in its folder (a save dialog: the name).
    pub default_path: Option<String>,
    pub filters: Option<Vec<DialogFilter>>,
}

pub struct OpenDialogTask(Option<dialog::OpenDialog>);

impl napi::Task for OpenDialogTask {
    type Output = Vec<String>;
    type JsValue = Vec<String>;

    fn compute(&mut self) -> Result<Vec<String>> {
        dialog::open(self.0.take().unwrap_or_default()).map_err(Error::from_reason)
    }

    fn resolve(&mut self, _env: napi::Env, output: Vec<String>) -> Result<Vec<String>> {
        Ok(output)
    }
}

/// Show the system file or folder picker over the window (a Promise of the paths picked;
/// empty when canceled).
#[napi]
pub fn show_open_dialog(
    options: Option<OpenDialogOptions>,
) -> napi::bindgen_prelude::AsyncTask<OpenDialogTask> {
    let o = options.map_or_else(dialog::OpenDialog::default, |o| dialog::OpenDialog {
        title: o.title,
        directory: o.directory.unwrap_or(false),
        multiple: o.multiple.unwrap_or(false),
        save: o.save.unwrap_or(false),
        default_path: o.default_path,
        filters: o
            .filters
            .unwrap_or_default()
            .into_iter()
            .map(|f| (f.name, f.extensions))
            .collect(),
    });
    napi::bindgen_prelude::AsyncTask::new(OpenDialogTask(Some(o)))
}

fn media_of(name: &str) -> Result<permissions::Media> {
    permissions::Media::from_name(name)
        .ok_or_else(|| Error::from_reason(format!("no such media permission: {name}")))
}

/// The system's permission for the `camera` or the `microphone`: granted, denied or prompt.
#[napi]
pub fn media_permission(name: String) -> Result<&'static str> {
    Ok(permissions::state(media_of(&name)?))
}

/// Ask the user for the `camera` or the `microphone`, if the system did not ask before (a Promise
/// of whether it is granted).
#[napi]
pub fn request_media_permission(
    env: &napi::Env,
    name: String,
) -> Result<napi::bindgen_prelude::Object<'_>> {
    let media = media_of(&name)?;
    let (deferred, promise) = env.create_deferred()?;
    permissions::request(media, move |granted| deferred.resolve(move |_| Ok(granted)));
    Ok(promise)
}

/// Show the window (also when minimized) and bring it to the front.
#[napi]
pub fn focus_window() -> Result<()> {
    platform::focus_window().map_err(Error::from_reason)
}

/// Stop the render and platform threads. Node can then exit.
#[napi]
pub fn destroy_root() -> Result<()> {
    stop_root();
    Ok(())
}

/// Stop the root's render thread (max 2 s) and close its window. Nothing when there is no root.
fn stop_root() {
    let host = HOST.lock().unwrap().take();
    if let Some(mut h) = host {
        let _ = h.tx.send(Msg::Shutdown);
        // The render thread ends first: its GL surface is made on the window's surface.
        let mut drawing = false;
        if let Some(t) = h.thread.take() {
            // A FIFO swap can block while the window is hidden. Do not hang Node on it.
            let deadline = Instant::now() + Duration::from_secs(2);
            while !t.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            drawing = !t.is_finished();
            if !drawing {
                let _ = t.join();
            }
        }
        if h.has_window {
            let _ = platform::send(platform::UserEvent::CloseWindow { drawing }, Duration::ZERO);
        }
    }
}
