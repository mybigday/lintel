//! GStreamer video backend (§4).
//!
//! Pipeline per Video node: `playbin3` with the video sink `vapostproc ! appsink` (`videoconvert`
//! where vapostproc is missing, which is every OS but Linux with VA-API).
//!
//! - **dmabuf path** (first choice with a GL window and vapostproc, `video_dmabuf.rs`): appsink
//!   caps are `memory:DMABuf` RGBA (`AB24`) with the modifiers that EGL can import as a 2D
//!   texture. Each frame becomes an EGLImage, a GL texture and a borrowed Skia image. No pixel
//!   goes through the CPU. Only with vapostproc: `videoconvert` makes no dmabuf.
//! - **YUV dmabuf path** (next, and first without vapostproc, such as V4L2 boards;
//!   `LINTEL_VIDEO_PATH=yuv-dmabuf`): appsink takes the decoder's NV12 dmabuf as it is
//!   (`identity`, no converter), EGL imports its planes as two textures (Y as R8, UV as
//!   GR88), and Skia converts them to RGB as it draws. No copy at all.
//! - **YUV path** (the fallback with a GL window, `LINTEL_VIDEO_PATH=yuv`): appsink takes
//!   the decoder's NV12 or I420 in system memory (a V4L2 hardware decoder gives NV12, so
//!   `videoconvert` passes it through), and Skia uploads the planes and converts them to RGB on
//!   the GPU. No conversion on the CPU: on a board without VA-API, the CPU converting 4K to
//!   RGBA reached about 10 fps.
//! - **copy path** (`LINTEL_VIDEO_PATH=copy`, and always on the offscreen backend): vapostproc
//!   or videoconvert converts to RGBA in system memory, and Skia uploads it on each draw. A5
//!   compares it with the dmabuf path.
//!
//! A zero-copy path that fails before its first frame (vapostproc and EGL agree on no format, a
//! software decoder gives no dmabuf, EGL refuses a frame) starts the player again on the next
//! path (dmabuf, YUV dmabuf, YUV). Later players skip it only when the cause is this machine:
//! EGL refused a frame, or the next path showed a frame of the same source. A bad file or URL
//! fails on every path and turns no path off.
//!
//! Frame timing: appsink runs with `sync=true` on the pipeline clock (the audio clock when the
//! file has audio), and `ts-offset` is minus one vblank. So the newest sample at frame time is
//! the newest frame with a PTS not later than the predicted present time (§4).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use gst::prelude::*;
use skia_safe::{gpu, images, AlphaType, ColorType, Data, Image, ImageInfo};

use crate::render::{EventBatch, Msg};
use crate::scene::{Style, Tag};
use crate::video::{VIDEO_BUFFER, VIDEO_END, VIDEO_ERROR, VIDEO_LOAD, VIDEO_PROGRESS, VIDEO_READY};
use crate::video_dmabuf::{Dmabuf, GlFrame};

/// A message from a GStreamer thread to the render thread.
pub struct VideoMsg {
    tag: Tag,
    /// Player id: messages of a replaced player are dropped.
    id: u64,
    kind: MsgKind,
}

enum MsgKind {
    /// The control thread built the pipeline.
    Created(Pipeline),
    Frame,
    Prerolled,
    Eos,
    Error(String),
    Buffering(i32),
    /// From the bus thread every `TICK`: the checks that must not wait for a paint (a stalled
    /// player sends no frames, so nothing repaints).
    Tick,
}

/// How often the bus thread sends `Tick`.
const TICK: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Path {
    /// Dmabuf RGBA from vapostproc.
    Dmabuf,
    /// The decoder's own NV12 dmabuf, imported as is (no converter, no copy).
    DmabufYuv,
    Yuv,
    Copy,
}

/// The shortest time between two restarts of a player after errors in play (`restart`).
const RESTART_GAP: Duration = Duration::from_secs(5);

/// A playing video with no new frame this long after a seek is started again (`restart`): some
/// hardware decoders stop without an error after a flushing seek (VP9 on the QCS6490's
/// qcom-iris before its fix), so the loop point would freeze.
const SEEK_STALL: Duration = Duration::from_secs(4);

/// A local file that has not prerolled this long after its player asked for a pipeline is
/// started again.
/// A pipeline built while another one stopped (a Video node replaced as it loads) can stay
/// before preroll with no error (seen with VA-API decoding, and once in CI): with no onLoad,
/// an app that waits for it hangs. A network source may take longer, so it is not covered.
const PREROLL_STALL: Duration = Duration::from_secs(3);

/// Frames this long after a restart show that it worked (`Player::recovered`).
const RECOVERED_AFTER: Duration = Duration::from_secs(1);

impl Path {
    fn zero_copy(self) -> bool {
        matches!(self, Path::Dmabuf | Path::DmabufYuv)
    }
}

/// One imported frame. GL resources and the sample live until the GPU is done with them.
struct Frame {
    image: Image,
    gl: Option<GlFrame>,
    _sample: Option<gst::Sample>, // keeps the dmabuf out of the decoder pool
}

/// The GStreamer objects of one player. The control thread builds them (opening the decoder
/// and the VA display took about 30 ms) and drops them (a state change to Null waits for the
/// streaming threads), so neither blocks a frame.
struct Pipeline {
    /// `playbin3`, or for a camera a `gst::Pipeline` (camera.rs).
    playbin: gst::Element,
    appsink: gst_app::AppSink,
    /// A camera node: its appsink is in camera.rs's registry while this pipeline lives.
    camera: Option<Tag>,
    /// A WebRTC track view: the track feeds this pipeline while it lives (rtc.rs).
    #[cfg(feature = "webrtc")]
    _rtc_view: Option<crate::rtc::View>,
    latest: Arc<Mutex<Option<gst::Sample>>>,
    bus_stop: Arc<AtomicBool>,
    bus_thread: Option<JoinHandle<()>>,
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        if let Some(tag) = self.camera {
            crate::camera::unregister(tag, &self.appsink);
        }
        self.bus_stop.store(true, Ordering::Relaxed);
        let _ = self.playbin.set_state(gst::State::Null);
        if let Some(t) = self.bus_thread.take() {
            let _ = t.join();
        }
    }
}

/// Logs a video call on the render thread that takes long: GStreamer calls there (state changes,
/// queries) can block while a pipeline prerolls, and then no frame and no event comes.
struct SlowCall {
    tag: Tag,
    what: &'static str,
    started: Instant,
}

impl SlowCall {
    fn new(tag: Tag, what: &'static str) -> Self {
        SlowCall {
            tag,
            what,
            started: Instant::now(),
        }
    }
}

impl Drop for SlowCall {
    fn drop(&mut self) {
        let took = self.started.elapsed();
        if took >= Duration::from_millis(200) {
            let (tag, what) = (self.tag, self.what);
            eprintln!(
                "[lintel] video {tag}: {what} took {} ms on the render thread",
                took.as_millis()
            );
        }
    }
}

/// Builds and stops of pipelines in flight (`Jobs::run`), so the control thread can wait for
/// them when the renderer ends.
#[derive(Clone, Default)]
struct Jobs(Arc<(Mutex<usize>, std::sync::Condvar)>);

impl Jobs {
    /// Run `work` on a thread of its own. Building or stopping a pipeline can block (playbin3
    /// stopped while it prerolls: seen with VA-API and with software decoders), and one that
    /// blocks must not hold up another video.
    fn run(&self, name: &str, work: impl FnOnce() + Send + 'static) {
        *self.0 .0.lock().unwrap() += 1;
        let jobs = self.clone();
        let spawned = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                work();
                let (count, done) = &*jobs.0;
                *count.lock().unwrap() -= 1;
                done.notify_all();
            });
        if let Err(e) = spawned {
            *self.0 .0.lock().unwrap() -= 1;
            eprintln!("[lintel] video: no thread for {name} ({e})");
        }
    }

    /// Wait until no job runs, at most `limit`.
    fn wait(&self, limit: Duration) {
        let (count, done) = &*self.0;
        let left = done
            .wait_timeout_while(count.lock().unwrap(), limit, |n| *n > 0)
            .map(|(n, _)| *n)
            .unwrap_or(0);
        if left > 0 {
            eprintln!("[lintel] video: {left} pipeline(s) still starting or stopping at exit");
        }
    }
}

/// Stop and free a pipeline. A stop that takes long is logged.
fn stop(pl: Pipeline) {
    let started = Instant::now();
    drop(pl);
    let took = started.elapsed();
    if took >= Duration::from_secs(1) {
        eprintln!(
            "[lintel] video: stopping a pipeline took {} ms",
            took.as_millis()
        );
    }
}

/// Work for the control thread.
enum Ctl {
    Create(CreateReq),
    Drop(Pipeline),
}

struct CreateReq {
    tag: Tag,
    id: u64,
    uri: String,
    convert: &'static str,
    caps: gst::Caps,
    ts_offset: i64,
    paused: bool,
    /// Network buffering (ms) for a source that has a `latency` property (rtspsrc).
    latency_ms: Option<u32>,
}

/// Render-thread state of one Video node. `pipeline` is None until the control thread has
/// built it; settings and seeks made before that are applied when it arrives.
struct Player {
    id: u64,
    path: Path,
    /// Zero-copy paths that failed for this source before its first frame (`fall_back`).
    skipped: Vec<Path>,
    /// When this source was last started again after an error in play (`restart`).
    restarted: Option<Instant>,
    /// Frames came a while after the last restart: it worked, so the next error may restart
    /// again before `RESTART_GAP` (a loop shorter than the gap that fails at each loop point).
    recovered: bool,
    uri: String,
    latency_ms: Option<u32>,
    pipeline: Option<Pipeline>,
    /// Bus messages that came before the pipeline (they race with `Created`).
    early: Vec<MsgKind>,
    /// A seek made before the pipeline prerolled (GStreamer drops one made sooner)
    pending_seek: Option<f64>,
    /// The pipeline prerolled once (its first `AsyncDone`): seeks work from then on.
    prerolled: bool,
    /// When this player asked for its pipeline (`PREROLL_STALL`, and the timings in the log).
    requested: Instant,
    /// When the last seek was made, until a frame comes after it (`SEEK_STALL`).
    seeked: Option<Instant>,
    paused: bool,
    looping: bool,
    volume: f64,
    muted: bool,
    loaded: bool,
    ended: bool,
    buffering: bool,
    /// The pipeline failed. GStreamer posts one error per failing element; JS gets the first.
    /// Commands do nothing until the source changes (a new player).
    failed: bool,
    ready: bool,
    import_failed: bool,
    progress_interval: Duration,
    last_progress: Instant,
    frame: Option<Frame>,
}

impl Player {
    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if self.failed || self.pipeline.is_none() {
            return;
        }
        if !paused && self.ended {
            self.seek(0.0);
            self.ended = false;
        }
        // A seek made while paused: its time to the first frame counts from now
        if !paused && self.seeked.is_some() {
            self.seeked = Some(Instant::now());
        }
        let state = if paused {
            gst::State::Paused
        } else {
            gst::State::Playing
        };
        if let Some(pl) = &self.pipeline {
            let _ = pl.playbin.set_state(state);
        }
    }

    fn seek(&mut self, seconds: f64) {
        let Some(pl) = self.pipeline.as_ref().filter(|_| self.prerolled) else {
            self.pending_seek = Some(seconds);
            return;
        };
        self.seeked = Some(Instant::now());
        let t = gst::ClockTime::from_nseconds((seconds.max(0.0) * 1e9) as u64);
        let _ = pl
            .playbin
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, t);
    }

    fn apply_audio(&self) {
        // Only playbin has the audio: a camera or a WebRTC track view has a picture only.
        let playbin = |pl: &&Pipeline| pl.playbin.find_property("volume").is_some();
        if let Some(pl) = self.pipeline.as_ref().filter(playbin) {
            pl.playbin.set_property("volume", self.volume);
            pl.playbin.set_property("mute", self.muted);
        }
    }

    fn position(&self) -> Option<f64> {
        self.pipeline
            .as_ref()
            .and_then(|pl| pl.playbin.query_position::<gst::ClockTime>())
            .map(|p| p.nseconds() as f64 / 1e9)
    }

    /// A failure in play may start this player again (`Videos::restart`): not twice within
    /// `RESTART_GAP`, unless the last restart played (a restart that fails at once goes to JS).
    fn may_restart(&self) -> bool {
        self.recovered || self.restarted.is_none_or(|t| t.elapsed() >= RESTART_GAP)
    }

    fn duration(&self) -> f64 {
        self.pipeline
            .as_ref()
            .and_then(|pl| pl.playbin.query_duration::<gst::ClockTime>())
            .map_or(0.0, |d| d.nseconds() as f64 / 1e9)
    }

    /// Handle one message for this player. Returns true if a new frame waits.
    fn handle(&mut self, tag: Tag, kind: MsgKind, events: &mut EventBatch) -> bool {
        if self.pipeline.is_none() {
            match kind {
                MsgKind::Created(pl) => {
                    self.pipeline = Some(pl);
                    let ms = self.requested.elapsed().as_millis();
                    eprintln!("[lintel] video {tag}: pipeline ready ({ms} ms)");
                    self.apply_audio();
                    self.set_paused(self.paused);
                    for k in std::mem::take(&mut self.early) {
                        self.handle(tag, k, events);
                    }
                    // A paused player prerolls one frame, which may have come before.
                    return true;
                }
                MsgKind::Frame => return true,
                MsgKind::Error(_) => {} // creation failed: there is no pipeline to wait for
                k => {
                    self.early.push(k);
                    return false;
                }
            }
        }
        match kind {
            MsgKind::Frame => return true,
            // Handled by `Videos::message`
            MsgKind::Tick => {}
            MsgKind::Created(_) => {}
            MsgKind::Prerolled => {
                if !self.prerolled {
                    self.prerolled = true;
                    if let Some(t) = self.pending_seek.take() {
                        self.seek(t);
                    }
                }
                if !self.loaded {
                    self.loaded = true;
                    let (w, h) = self
                        .pipeline
                        .as_ref()
                        .and_then(|pl| pl.appsink.static_pad("sink"))
                        .and_then(|pad| pad.current_caps())
                        .and_then(|caps| {
                            let s = caps.structure(0)?;
                            Some((s.get::<i32>("width").ok()?, s.get::<i32>("height").ok()?))
                        })
                        .unwrap_or((0, 0));
                    events.video(tag, VIDEO_LOAD, [self.duration(), w as f64, h as f64], "");
                    let ms = self.requested.elapsed().as_millis();
                    eprintln!("[lintel] video {tag}: loaded ({ms} ms)");
                }
            }
            MsgKind::Eos => {
                if self.looping || crate::camera::loops(&self.uri) {
                    self.seek(0.0);
                } else {
                    self.ended = true;
                    events.video(tag, VIDEO_END, [0.0; 3], "");
                }
            }
            MsgKind::Error(e) => {
                if !self.failed {
                    self.failed = true;
                    eprintln!("[lintel] video {tag}: error: {e}");
                    events.video(tag, VIDEO_ERROR, [0.0; 3], &e);
                }
            }
            MsgKind::Buffering(percent) => {
                let buffering = percent < 100;
                if buffering != self.buffering {
                    self.buffering = buffering;
                    events.video(tag, VIDEO_BUFFER, [buffering as u8 as f64, 0.0, 0.0], "");
                }
            }
        }
        false
    }
}

pub struct Videos {
    ok: bool,
    ctl: Option<Sender<Ctl>>,
    ctl_thread: Option<JoinHandle<()>>,
    dmabuf: Option<Dmabuf>,
    /// A GL context is there (`attach_gpu`): the YUV path can upload planes.
    gpu: bool,
    /// Zero-copy paths that do not work on this machine: EGL refused a frame, or the path failed
    /// before the first frame and the next path then showed one for the same source (a bad
    /// file or URL fails on every path, so it does not count). Later players skip them.
    failed_paths: Vec<Path>,
    path_override: Option<Path>,
    has_vapostproc: bool,
    interval: Duration,
    next_id: u64,
    players: HashMap<Tag, Player>,
    /// False until the renderer knows whether GL is there (the window comes after the first
    /// commit). Until then video nodes wait here, so they do not start on the wrong path.
    ready: bool,
    pending: Vec<Tag>,
    images: HashMap<Tag, Image>,
    /// Frames replaced in this frame, and in the frame before. Released one frame late, so the
    /// GPU has finished the frame that sampled them.
    retired: Vec<Frame>,
    retired_prev: Vec<Frame>,
}

impl Videos {
    pub fn new(tx: Sender<Msg>) -> Self {
        let ok = match crate::os::gst_init() {
            Ok(()) => true,
            Err(e) => {
                eprintln!("[lintel] GStreamer init failed: {e}");
                false
            }
        };
        let path_override = match std::env::var("LINTEL_VIDEO_PATH").as_deref() {
            Ok("copy") => Some(Path::Copy),
            Ok("dmabuf") => Some(Path::Dmabuf),
            Ok("yuv") => Some(Path::Yuv),
            Ok("yuv-dmabuf") => Some(Path::DmabufYuv),
            _ => None,
        };
        let (ctl, ctl_thread) = if ok {
            let (ctx, crx) = crossbeam_channel::unbounded::<Ctl>();
            let thread = std::thread::Builder::new()
                .name("video-ctl".into())
                .spawn(move || {
                    // Each build and stop on a thread of its own (`Jobs::run`). Messages carry
                    // the player id, so their order does not matter.
                    let jobs = Jobs::default();
                    for work in crx {
                        match work {
                            Ctl::Create(req) => {
                                let tx = tx.clone();
                                jobs.run("video-build", move || {
                                    let (tag, id) = (req.tag, req.id);
                                    let kind = match build(req, &tx) {
                                        Ok(pl) => MsgKind::Created(pl),
                                        Err(e) => MsgKind::Error(e),
                                    };
                                    let _ = tx.send(Msg::Video(VideoMsg { tag, id, kind }));
                                });
                            }
                            Ctl::Drop(pl) => jobs.run("video-drop", move || stop(pl)),
                        }
                    }
                    jobs.wait(Duration::from_secs(3));
                })
                .ok();
            (Some(ctx), thread)
        } else {
            (None, None)
        };
        Videos {
            ok: ok && ctl_thread.is_some(),
            ctl,
            ctl_thread,
            dmabuf: None,
            gpu: false,
            failed_paths: Vec::new(),
            path_override,
            has_vapostproc: ok && gst::ElementFactory::find("vapostproc").is_some(),
            interval: Duration::from_micros(16_667),
            next_id: 0,
            players: HashMap::new(),
            ready: false,
            pending: Vec::new(),
            images: HashMap::new(),
            retired: Vec::new(),
            retired_prev: Vec::new(),
        }
    }

    /// The backend is known (offscreen, or the GL context is current). Returns the video nodes
    /// that waited; the renderer syncs them again.
    pub fn set_ready(&mut self) -> Vec<Tag> {
        self.ready = true;
        std::mem::take(&mut self.pending)
    }

    /// Call on the render thread once the GPU context is current, before `set_ready`.
    pub fn attach_gpu(&mut self, display: &glutin::display::Display) {
        self.gpu = true;
        match Dmabuf::load(display) {
            Ok(d) => self.dmabuf = Some(d),
            Err(e) => {
                eprintln!("[lintel] video: no zero-copy import ({e}), using the copy path")
            }
        }
    }

    pub fn set_interval(&mut self, interval: Duration) {
        self.interval = interval;
    }

    /// The path for a new player: the first zero-copy path that this machine supports and that
    /// has not failed (here, or for this source: `skip`), else the YUV path (with GL) or the copy
    /// path.
    fn path(&self, skip: &[Path]) -> Path {
        if !self.gpu {
            return Path::Copy;
        }
        let candidates: &[Path] = match self.path_override {
            Some(p @ (Path::Copy | Path::Yuv)) => return p,
            Some(Path::Dmabuf) => &[Path::Dmabuf],
            Some(Path::DmabufYuv) => &[Path::DmabufYuv],
            None => &[Path::Dmabuf, Path::DmabufYuv],
        };
        let supported = |p: &Path| match (p, &self.dmabuf) {
            // Only vapostproc makes dmabuf RGBA from what the decoder gives.
            (Path::Dmabuf, Some(d)) => self.has_vapostproc && d.caps().is_some(),
            (Path::DmabufYuv, Some(d)) => d.nv12_caps().is_some(),
            _ => false,
        };
        candidates
            .iter()
            .copied()
            .find(|p| supported(p) && !self.failed_paths.contains(p) && !skip.contains(p))
            .unwrap_or(Path::Yuv)
    }

    pub fn sync(&mut self, tag: Tag, style: &Style) {
        let _slow = SlowCall::new(tag, "sync");
        if !self.ok {
            return;
        }
        if !self.ready {
            if !self.pending.contains(&tag) {
                self.pending.push(tag);
            }
            return;
        }
        let uri = style
            .source
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(to_uri);
        let Some(uri) = uri else {
            self.remove(tag);
            return;
        };
        if self.players.get(&tag).is_some_and(|p| p.uri != uri) {
            self.remove(tag);
        }
        if !self.players.contains_key(&tag) {
            let latency = style.network_caching_ms.map(|ms| ms.round() as u32);
            let player = self.create(tag, uri, latency, style.paused, style.looping, Vec::new());
            self.players.insert(tag, player);
        }
        let p = self.players.get_mut(&tag).unwrap();
        p.volume = style.volume.clamp(0.0, 1.0) as f64;
        p.muted = style.muted;
        p.apply_audio();
        p.looping = style.looping;
        p.progress_interval =
            Duration::from_secs_f32(style.progress_interval_ms.max(16.0) / 1000.0);
        if p.paused != style.paused {
            p.set_paused(style.paused);
        }
    }

    /// Ask the control thread for a pipeline. The player works (stores settings) at once.
    fn create(
        &mut self,
        tag: Tag,
        uri: String,
        latency_ms: Option<u32>,
        paused: bool,
        looping: bool,
        skip: Vec<Path>,
    ) -> Player {
        self.next_id += 1;
        let id = self.next_id;
        // A camera runs on the copy path: photos and scans read its frames in system memory. A
        // WebRTC track gives frames in system memory.
        let path = if uri.starts_with(crate::camera::URI_PREFIX) || is_rtc(&uri) {
            Path::Copy
        } else {
            self.path(&skip)
        };
        let caps = match (path, &self.dmabuf) {
            (Path::Dmabuf, Some(d)) => d.caps().unwrap(),
            (Path::DmabufYuv, Some(d)) => d.nv12_caps().unwrap(),
            (Path::Yuv | Path::DmabufYuv, _) => gst::Caps::builder("video/x-raw")
                .field("format", gst::List::new(["NV12", "I420"]))
                .build(),
            _ => gst::Caps::builder("video/x-raw")
                .field("format", "RGBA")
                .build(),
        };
        eprintln!("[lintel] video {tag}: {path:?} path, {uri}");
        if let Some(ctl) = &self.ctl {
            let _ = ctl.send(Ctl::Create(CreateReq {
                tag,
                id,
                uri: uri.clone(),
                // vapostproc only for the dmabuf path. In system memory (the copy path) its
                // rows are padded (608x342 RGBA: stride 2560) but the buffer has the unpadded
                // size, so the last rows are missing and the frame is refused; its colours were
                // also wrong (design §11.6). A camera frame is read on the CPU (photo, scan) anyway,
                // and one driver crashed on a 468x240 frame.
                convert: if path == Path::DmabufYuv {
                    // The decoder's buffers as they are
                    "identity"
                } else if self.has_vapostproc
                    && path == Path::Dmabuf
                    && !uri.starts_with(crate::camera::URI_PREFIX)
                    && !is_rtc(&uri)
                {
                    "vapostproc"
                } else {
                    "videoconvert"
                },
                caps,
                ts_offset: -(self.interval.as_nanos() as i64),
                paused,
                latency_ms,
            }));
        }
        Player {
            skipped: skip,
            restarted: None,
            recovered: false,
            seeked: None,
            id,
            path,
            uri,
            latency_ms,
            pipeline: None,
            early: Vec::new(),
            pending_seek: None,
            prerolled: false,
            requested: Instant::now(),
            paused,
            looping,
            volume: 1.0,
            muted: false,
            loaded: false,
            ended: false,
            buffering: false,
            failed: false,
            ready: false,
            import_failed: false,
            progress_interval: Duration::from_millis(250),
            last_progress: Instant::now(),
            frame: None,
        }
    }

    pub fn command(&mut self, tag: Tag, name: &str, args: &[f64]) {
        let _slow = SlowCall::new(tag, "command");
        let Some(p) = self.players.get_mut(&tag) else {
            return;
        };
        if p.failed {
            // A retry (an app's replay after an error does seek(0) and play): build the pipeline
            // again from the same source. Pause and stop stay no-ops.
            if matches!(name, "play" | "resume" | "seek") {
                self.retry(tag);
                self.command(tag, name, args);
            }
            return;
        }
        if name == "resume" && p.ended {
            // VLC's resume opens the media again: a live stream that ended reconnects, a file
            // plays from the start.
            p.paused = false;
            self.retry(tag);
            return;
        }
        match name {
            "play" | "resume" => p.set_paused(false),
            "pause" => p.set_paused(true),
            "stop" => {
                p.set_paused(true);
                p.seek(0.0);
            }
            "seek" => {
                p.seek(args.first().copied().unwrap_or(0.0));
                p.ended = false;
            }
            _ => eprintln!("[lintel] video: unknown command {name}"),
        }
    }

    /// Replace a failed player with a new one for the same source and settings.
    fn retry(&mut self, tag: Tag) {
        let Some(old) = self.players.get(&tag) else {
            return;
        };
        let (uri, paused, looping) = (old.uri.clone(), old.paused, old.looping);
        let (volume, muted, interval) = (old.volume, old.muted, old.progress_interval);
        let latency = old.latency_ms;
        self.remove(tag);
        let mut p = self.create(tag, uri, latency, paused, looping, Vec::new());
        p.volume = volume;
        p.muted = muted;
        p.progress_interval = interval;
        self.players.insert(tag, p);
    }

    /// Hand a pipeline to the control thread to stop and free.
    fn dispose(&self, pl: Pipeline) {
        if let Some(ctl) = &self.ctl {
            if let Err(e) = ctl.send(Ctl::Drop(pl)) {
                drop(e); // the thread is gone: drop here
            }
        }
    }

    pub fn remove(&mut self, tag: Tag) {
        let _slow = SlowCall::new(tag, "remove");
        self.pending.retain(|t| *t != tag);
        if let Some(mut p) = self.players.remove(&tag) {
            if let Some(f) = p.frame.take() {
                self.retired.push(f);
            }
            if let Some(pl) = p.pipeline.take() {
                self.dispose(pl);
            }
        }
        self.images.remove(&tag);
    }

    /// A zero-copy path did not work for this player before its first frame: start it again on
    /// the next path (with its settings), and do not try that path for later players.
    /// A zero-copy path did not work for this player before its first frame: start it again on
    /// the next path (with its settings). `machine`: the cause is this machine, not the source
    /// (EGL refused a frame), so later players skip the path at once; otherwise only when the
    /// next path shows a frame (`update`).
    fn fall_back(&mut self, tag: Tag, why: &str, machine: bool) {
        let Some(mut old) = self.players.remove(&tag) else {
            return;
        };
        eprintln!(
            "[lintel] video {tag}: the {:?} path failed ({why}), trying the next",
            old.path
        );
        if machine && !self.failed_paths.contains(&old.path) {
            self.failed_paths.push(old.path);
        }
        if let Some(f) = old.frame.take() {
            self.retired.push(f);
        }
        if let Some(pl) = old.pipeline.take() {
            self.dispose(pl);
        }
        let mut skip = std::mem::take(&mut old.skipped);
        skip.push(old.path);
        let mut p = self.create(tag, old.uri, old.latency_ms, old.paused, old.looping, skip);
        p.volume = old.volume;
        p.muted = old.muted;
        p.progress_interval = old.progress_interval;
        p.pending_seek = old.pending_seek;
        self.players.insert(tag, p);
    }

    /// A player that showed frames failed in play (a hardware decoder that fails on a seek,
    /// such as at a loop point): start it again on the same path where it stopped, or at 0 when
    /// it loops and was at the end. At most once per `RESTART_GAP`: an error sooner goes to JS.
    fn restart(&mut self, tag: Tag, why: &str) {
        let Some(mut old) = self.players.remove(&tag) else {
            return;
        };
        let duration = old.duration();
        let at = old.position().unwrap_or(0.0);
        let at = if old.looping && duration > 0.0 && at > duration - 1.0 {
            0.0
        } else {
            at
        };
        eprintln!("[lintel] video {tag}: {why}, starting again at {at:.1} s");
        if let Some(f) = old.frame.take() {
            self.retired.push(f);
        }
        if let Some(pl) = old.pipeline.take() {
            self.dispose(pl);
        }
        let mut p = self.create(
            tag,
            old.uri,
            old.latency_ms,
            old.paused,
            old.looping,
            Vec::new(),
        );
        p.volume = old.volume;
        p.muted = old.muted;
        p.progress_interval = old.progress_interval;
        p.pending_seek = old.pending_seek.or((at > 0.0).then_some(at));
        p.restarted = Some(Instant::now());
        // One onLoad for JS: none again if it saw one, and one if the old pipeline never loaded.
        p.loaded = old.loaded;
        self.players.insert(tag, p);
    }

    pub fn message(&mut self, msg: VideoMsg, events: &mut EventBatch) -> bool {
        let VideoMsg { tag, id, kind } = msg;
        let _slow = SlowCall::new(
            tag,
            match &kind {
                MsgKind::Created(_) => "pipeline ready",
                MsgKind::Frame => "frame",
                MsgKind::Prerolled => "preroll",
                MsgKind::Eos => "end",
                MsgKind::Error(_) => "error",
                MsgKind::Buffering(_) => "buffering",
                MsgKind::Tick => "tick",
            },
        );
        if let MsgKind::Tick = kind {
            if self.players.get(&tag).is_some_and(|p| p.id == id) {
                self.watch(tag, events);
            }
            return false;
        }
        if let MsgKind::Error(e) = &kind {
            let first_try = self
                .players
                .get(&tag)
                .is_some_and(|p| p.id == id && p.path.zero_copy() && !p.ready);
            if first_try {
                let why = e.clone();
                self.fall_back(tag, &why, false);
                return false;
            }
            let in_play = self
                .players
                .get(&tag)
                .is_some_and(|p| p.id == id && p.ready && !p.failed && p.may_restart());
            if in_play {
                let why = e.clone();
                self.restart(tag, &format!("failed in play ({why})"));
                return false;
            }
        }
        match self.players.get_mut(&tag).filter(|p| p.id == id) {
            Some(p) => p.handle(tag, kind, events),
            None => {
                // The node was removed or got a new source while the pipeline was built.
                if let MsgKind::Created(pl) = kind {
                    self.dispose(pl);
                }
                false
            }
        }
    }

    /// Import the newest sample of each player. Call before paint, with the GL context current.
    pub fn update(
        &mut self,
        mut gr: Option<&mut gpu::DirectContext>,
        events: &mut EventBatch,
    ) -> bool {
        let mut changed = false;
        let mut fall_back = Vec::new();
        for (&tag, p) in self.players.iter_mut() {
            let Some(pl) = &p.pipeline else {
                continue;
            };
            let Some(sample) = pl.latest.lock().unwrap().take() else {
                continue;
            };
            p.seeked = None;
            if p.restarted.is_some_and(|t| t.elapsed() >= RECOVERED_AFTER) {
                p.recovered = true;
            }
            let frame = match (&self.dmabuf, gr.as_deref_mut()) {
                (Some(d), Some(gr)) if is_dmabuf(&sample) => {
                    d.import(gr, &sample).map(|(image, gl)| Frame {
                        image,
                        gl: Some(gl),
                        _sample: Some(sample),
                    })
                }
                (_, Some(gr)) if is_yuv(&sample) => import_yuv(gr, sample),
                _ => import_copy(sample),
            };
            let Some(frame) = frame else {
                // No frame shown yet (preroll can come before the first import)
                if p.path.zero_copy() && !p.ready {
                    fall_back.push(tag);
                    continue;
                }
                if !p.import_failed {
                    p.import_failed = true;
                    eprintln!("[lintel] video {tag}: frame import failed");
                }
                continue;
            };
            if !p.loaded {
                // A live source (a camera, RTSP) does not preroll: its first frame is the load.
                p.loaded = true;
                let (w, h) = (frame.image.width() as f64, frame.image.height() as f64);
                events.video(tag, VIDEO_LOAD, [p.duration(), w, h], "");
                let ms = p.requested.elapsed().as_millis();
                eprintln!("[lintel] video {tag}: loaded ({ms} ms)");
            }
            self.images.insert(tag, frame.image.clone());
            if let Some(old) = p.frame.replace(frame) {
                self.retired.push(old);
            }
            if !p.ready {
                p.ready = true;
                if p.restarted.is_none() {
                    events.video(tag, VIDEO_READY, [0.0; 3], "");
                }
                for failed in p.skipped.drain(..) {
                    if !self.failed_paths.contains(&failed) {
                        eprintln!(
                            "[lintel] video {tag}: the {failed:?} path does not work here; \
                             later videos skip it"
                        );
                        self.failed_paths.push(failed);
                    }
                }
            }
            changed = true;
        }
        for tag in fall_back {
            self.fall_back(tag, "EGL did not import a frame", true);
        }
        changed
    }

    /// On each `Tick` of a player: progress events, and the restart of a player that stalled
    /// after a seek. Here, not in `update`: a stalled player sends no frames, so no paint comes.
    fn watch(&mut self, tag: Tag, events: &mut EventBatch) {
        let Some(p) = self.players.get_mut(&tag) else {
            return;
        };
        let Some(pl) = &p.pipeline else {
            return;
        };
        let now = Instant::now();
        if !p.prerolled
            && !p.failed
            && p.uri.starts_with("file:")
            && now - p.requested >= PREROLL_STALL
            && p.may_restart()
        {
            self.restart(tag, "no preroll");
            return;
        }
        if p.ready
            && !p.paused
            && !p.ended
            && !p.failed
            && !p.buffering
            && p.seeked.is_some_and(|t| now - t >= SEEK_STALL)
            && p.may_restart()
        {
            self.restart(tag, "no frame after a seek");
            return;
        }
        if !p.paused && !p.ended && now - p.last_progress >= p.progress_interval {
            p.last_progress = now;
            if let Some(pos) = pl.playbin.query_position::<gst::ClockTime>() {
                let current = pos.nseconds() as f64 / 1e9;
                events.video(tag, VIDEO_PROGRESS, [current, p.duration(), 0.0], "");
            }
        }
    }

    pub fn images(&self) -> &HashMap<Tag, Image> {
        &self.images
    }

    /// Call after the frame is submitted.
    pub fn frame_done(&mut self) {
        let old = std::mem::replace(&mut self.retired_prev, std::mem::take(&mut self.retired));
        for f in old {
            self.release(f);
        }
    }

    fn release(&self, frame: Frame) {
        let Frame { image, gl, _sample } = frame;
        drop(image);
        if let (Some(gl), Some(d)) = (gl, &self.dmabuf) {
            d.release(gl);
        }
    }
}

impl Drop for Videos {
    fn drop(&mut self) {
        for (_, mut p) in std::mem::take(&mut self.players) {
            if let Some(pl) = p.pipeline.take() {
                self.dispose(pl);
            }
            if let Some(f) = p.frame.take() {
                self.retired.push(f);
            }
        }
        // The control thread ends when its queue is empty and closed.
        self.ctl = None;
        if let Some(t) = self.ctl_thread.take() {
            let _ = t.join();
        }
        self.images.clear();
        for f in std::mem::take(&mut self.retired)
            .into_iter()
            .chain(std::mem::take(&mut self.retired_prev))
        {
            self.release(f);
        }
    }
}

/// Build and start a pipeline (control thread): `playbin3` with the video sink
/// `<convert> ! appsink`.
fn build(req: CreateReq, tx: &Sender<Msg>) -> Result<Pipeline, String> {
    let CreateReq {
        tag,
        id,
        uri,
        convert,
        caps,
        ts_offset,
        paused,
        latency_ms,
    } = req;
    let camera = uri.strip_prefix(crate::camera::URI_PREFIX);
    #[cfg(feature = "webrtc")]
    let mut rtc_view = None;
    let bin = gst::parse::bin_from_description(&format!("{convert} ! appsink name=sink"), true)
        .map_err(|e| e.to_string())?;
    let appsink = bin
        .by_name("sink")
        .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
        .ok_or("no appsink")?;
    appsink.set_caps(Some(&caps));
    // A WebRTC track is live and already late: show each frame as it comes.
    appsink.set_property("sync", !is_rtc(&uri));
    appsink.set_property("ts-offset", ts_offset);
    appsink.set_max_buffers(2);
    let latest: Arc<Mutex<Option<gst::Sample>>> = Arc::default();
    {
        let latest = latest.clone();
        let tx = tx.clone();
        let callbacks = gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let sample = if is_yuv(&sample) {
                    cached_copy(&sample).unwrap_or(sample)
                } else {
                    sample
                };
                *latest.lock().unwrap() = Some(sample);
                let _ = tx.send(Msg::Video(VideoMsg {
                    tag,
                    id,
                    kind: MsgKind::Frame,
                }));
                Ok(gst::FlowSuccess::Ok)
            })
            .new_preroll(|_| Ok(gst::FlowSuccess::Ok));
        appsink.set_callbacks(callbacks.build());
        // We read plane offset and stride from VideoMeta. vapostproc needs this answer before
        // it outputs dmabuf (tiled buffers have padded strides). A probe on the allocation
        // query, not appsink's propose-allocation callback, which is GStreamer 1.24 only.
        if let Some(pad) = appsink.static_pad("sink") {
            pad.add_probe(gst::PadProbeType::QUERY_DOWNSTREAM, |_, info| {
                if let Some(gst::PadProbeData::Query(query)) = &mut info.data {
                    if let gst::QueryViewMut::Allocation(q) = query.view_mut() {
                        q.add_allocation_meta::<gst_video::VideoMeta>(None);
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }
    }
    let playbin = match camera {
        // A camera: `<device source> ! <convert> ! appsink` (camera.rs)
        Some(id) => {
            let source = crate::camera::source(id)?;
            // Many cameras give MJPEG (some only MJPEG): decodebin decodes it, and passes raw
            // video on as it is. Its output pad comes once it knows the stream.
            let decode = gst::ElementFactory::make("decodebin")
                .build()
                .map_err(|e| e.to_string())?;
            let pipeline = gst::Pipeline::new();
            pipeline
                .add_many([&source, &decode, bin.upcast_ref()])
                .map_err(|e| e.to_string())?;
            source.link(&decode).map_err(|e| e.to_string())?;
            let sink_pad = bin.static_pad("sink").ok_or("no sink pad")?;
            decode.connect_pad_added(move |_, pad| {
                // Raw input passes through with no caps set yet: ask the pad.
                let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
                let is_video = caps
                    .structure(0)
                    .is_some_and(|s| s.name().starts_with("video/"));
                if is_video && !sink_pad.is_linked() {
                    if let Err(e) = pad.link(&sink_pad) {
                        eprintln!("[lintel] camera: cannot link the decoded video: {e:?}");
                    }
                }
            });
            crate::camera::register(tag, &appsink);
            pipeline.upcast::<gst::Element>()
        }
        #[cfg(feature = "webrtc")]
        None if is_rtc(&uri) => {
            // A WebRTC track: `appsrc ! <convert> ! appsink`, fed by the track (rtc.rs).
            let (source, view) = crate::rtc::view(&uri)?;
            let pipeline = gst::Pipeline::new();
            pipeline
                .add_many([&source, bin.upcast_ref()])
                .map_err(|e| e.to_string())?;
            source.link(&bin).map_err(|e| e.to_string())?;
            rtc_view = Some(view);
            pipeline.upcast::<gst::Element>()
        }
        None => {
            let playbin = gst::ElementFactory::make("playbin3")
                .property("uri", &uri)
                .build()
                .map_err(|e| e.to_string())?;
            playbin.set_property_from_str("flags", "video+audio+soft-volume");
            playbin.set_property("video-sink", &bin);
            playbin
        }
    };
    if let Some(ms) = latency_ms.filter(|_| camera.is_none() && !is_rtc(&uri)) {
        playbin.connect("source-setup", false, move |args| {
            if let Some(src) = args.get(1).and_then(|v| v.get::<gst::Element>().ok()) {
                set_latency(&src, ms);
            }
            None
        });
    }

    let bus = playbin.bus().ok_or("no bus")?;
    let bus_stop = Arc::new(AtomicBool::new(false));
    let bus_thread = {
        let stop = bus_stop.clone();
        let tx = tx.clone();
        std::thread::Builder::new()
            .name("video-bus".into())
            .spawn(move || {
                let mut last_tick = Instant::now();
                // What GStreamer could not find (playbin's `missing-plugin` messages, e.g.
                // "H.264 (High Profile) decoder"): the error that follows says only "Internal
                // data stream error".
                let mut missing: Vec<String> = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    if last_tick.elapsed() >= TICK {
                        last_tick = Instant::now();
                        let kind = MsgKind::Tick;
                        if tx.send(Msg::Video(VideoMsg { tag, id, kind })).is_err() {
                            break;
                        }
                    }
                    let wait = gst::ClockTime::from_mseconds(TICK.as_millis() as u64);
                    let Some(msg) = bus.timed_pop(wait) else {
                        continue;
                    };
                    use gst::MessageView as M;
                    let kind = match msg.view() {
                        M::Eos(_) => MsgKind::Eos,
                        M::Error(e) if missing.is_empty() => MsgKind::Error(e.error().to_string()),
                        M::Error(e) => MsgKind::Error(format!(
                            "{} (missing: {})",
                            e.error(),
                            missing.join(", ")
                        )),
                        M::Element(e) => {
                            let Some(s) = e.structure().filter(|s| s.name() == "missing-plugin")
                            else {
                                continue;
                            };
                            if let Ok(name) = s.get::<String>("name") {
                                if !missing.contains(&name) {
                                    missing.push(name);
                                }
                            }
                            continue;
                        }
                        M::Buffering(b) => MsgKind::Buffering(b.percent()),
                        M::AsyncDone(_) => MsgKind::Prerolled,
                        _ => continue,
                    };
                    if tx.send(Msg::Video(VideoMsg { tag, id, kind })).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?
    };
    let pipeline = Pipeline {
        playbin,
        appsink,
        camera: camera.map(|_| tag),
        #[cfg(feature = "webrtc")]
        _rtc_view: rtc_view,
        latest,
        bus_stop,
        bus_thread: Some(bus_thread),
    };
    // Paused still prerolls, so the first frame shows. The render thread applies the newest
    // state again when the pipeline arrives.
    let state = if paused {
        gst::State::Paused
    } else {
        gst::State::Playing
    };
    pipeline
        .playbin
        .set_state(state)
        .map_err(|e| e.to_string())?;
    Ok(pipeline)
}

/// A `webrtc://<track>` source (rtc.rs).
fn is_rtc(uri: &str) -> bool {
    uri.starts_with("webrtc://")
}

/// Set the network buffering of a source element that has a `latency` property in ms (rtspsrc
/// takes a guint, srtsrc a gint).
fn set_latency(src: &gst::Element, ms: u32) {
    let Some(spec) = src.find_property("latency") else {
        return;
    };
    if spec.value_type() == u32::static_type() {
        src.set_property("latency", ms);
    } else if spec.value_type() == i32::static_type() {
        src.set_property("latency", ms.min(i32::MAX as u32) as i32);
    }
}

fn to_uri(source: &str) -> String {
    if source.contains("://") {
        return source.to_string();
    }
    gst::glib::filename_to_uri(source, None)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| source.to_string())
}

fn is_dmabuf(sample: &gst::Sample) -> bool {
    sample
        .caps()
        .and_then(|c| c.features(0))
        .is_some_and(|f| f.contains("memory:DMABuf"))
}

/// The YUV path: copy the frame into normal memory here, on the streaming thread. A V4L2 decoder
/// gives buffers that the CPU reads slowly (not cached), and the upload on the render thread
/// read them for 24 to 56 ms per frame on a QCS6490 (longer than a vblank).
fn cached_copy(sample: &gst::Sample) -> Option<gst::Sample> {
    let buffer = sample.buffer()?;
    let bytes = buffer.map_readable().ok()?.as_slice().to_vec();
    let mut copy = gst::Buffer::from_mut_slice(bytes);
    {
        let copy = copy.get_mut()?;
        copy.set_pts(buffer.pts());
        if let Some(m) = buffer.meta::<gst_video::VideoMeta>() {
            gst_video::VideoMeta::add_full(
                copy,
                m.video_frame_flags(),
                m.format(),
                m.width(),
                m.height(),
                m.offset(),
                m.stride(),
            )
            .ok()?;
        }
    }
    Some(
        gst::Sample::builder()
            .buffer(&copy)
            .caps(&sample.caps()?.to_owned())
            .build(),
    )
}

fn is_yuv(sample: &gst::Sample) -> bool {
    sample
        .caps()
        .and_then(|c| c.structure(0))
        .and_then(|s| s.get::<&str>("format").ok())
        .is_some_and(|f| f == "NV12" || f == "I420")
}

/// The YUV path: upload the planes of an NV12 or I420 frame; Skia converts them to RGB on the
/// GPU as it draws.
fn import_yuv(gr: &mut gpu::DirectContext, sample: gst::Sample) -> Option<Frame> {
    use gst_video::{VideoColorMatrix, VideoColorRange, VideoFormat};
    use skia_safe::yuva_info::{PlaneConfig, Subsampling};
    use skia_safe::{Pixmap, YUVAInfo, YUVAPixmaps, YUVColorSpace};

    let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
    let buffer = sample.buffer()?;
    let (offsets, strides): (Vec<usize>, Vec<i32>) = match buffer.meta::<gst_video::VideoMeta>() {
        Some(m) => (m.offset().to_vec(), m.stride().to_vec()),
        None => (info.offset().to_vec(), info.stride().to_vec()),
    };
    let map = buffer.map_readable().ok()?;
    let (w, h) = (info.width() as i32, info.height() as i32);
    let full = info.colorimetry().range() == VideoColorRange::Range0_255;
    let color_space = match (info.colorimetry().matrix(), full) {
        (VideoColorMatrix::Bt709, false) => YUVColorSpace::Rec709_Limited,
        (VideoColorMatrix::Bt709, true) => YUVColorSpace::Rec709_Full,
        (VideoColorMatrix::Bt2020, false) => YUVColorSpace::BT2020_8bit_Limited,
        (VideoColorMatrix::Bt2020, true) => YUVColorSpace::BT2020_8bit_Full,
        (_, false) => YUVColorSpace::Rec601_Limited,
        (_, true) => YUVColorSpace::JPEG_Full,
    };
    let (config, planes): (PlaneConfig, &[(ColorType, i32, i32)]) = match info.format() {
        VideoFormat::Nv12 => (
            PlaneConfig::Y_UV,
            &[(ColorType::Gray8, 1, 1), (ColorType::R8G8UNorm, 2, 2)],
        ),
        VideoFormat::I420 => (
            PlaneConfig::Y_U_V,
            &[
                (ColorType::Gray8, 1, 1),
                (ColorType::Gray8, 2, 2),
                (ColorType::Gray8, 2, 2),
            ],
        ),
        _ => return None,
    };
    let yuva = YUVAInfo::new((w, h), config, Subsampling::S420, color_space, None, None)?;
    let mut pixmaps: [Pixmap; YUVAPixmaps::MAX_PLANES] = Default::default();
    for (i, &(ct, dx, dy)) in planes.iter().enumerate() {
        let pw = (w + dx - 1) / dx;
        let ph = (h + dy - 1) / dy;
        let stride = *strides.get(i)? as usize;
        let start = *offsets.get(i)?;
        let len = stride * (ph as usize - 1) + pw as usize * ct.bytes_per_pixel();
        let bytes = map.get(start..start + len)?;
        // SAFETY: Pixmap takes `&mut [u8]`, but the upload below only reads the planes, and the
        // mapping outlives it.
        let bytes =
            unsafe { std::slice::from_raw_parts_mut(bytes.as_ptr() as *mut u8, bytes.len()) };
        let ii = ImageInfo::new((pw, ph), ct, AlphaType::Opaque, None);
        pixmaps[i] = Pixmap::new(&ii, bytes, stride)?;
    }
    // The pixmaps borrow the mapped buffer, which outlives the upload (it copies).
    let yuva_pixmaps = unsafe { YUVAPixmaps::from_external_pixmaps(&yuva, &pixmaps)? };
    let image = gpu::images::texture_from_yuva_pixmaps(gr, &yuva_pixmaps, None, None, None)?;
    Some(Frame {
        image,
        gl: None,
        _sample: None,
    })
}

fn import_copy(sample: gst::Sample) -> Option<Frame> {
    let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
    let buffer = sample.buffer()?;
    let (offset, stride) = match buffer.meta::<gst_video::VideoMeta>() {
        Some(m) => (m.offset()[0], m.stride()[0]),
        None => (info.offset()[0], info.stride()[0]),
    };
    let map = buffer.map_readable().ok()?;
    let ii = ImageInfo::new(
        (info.width() as i32, info.height() as i32),
        ColorType::RGBA8888,
        AlphaType::Premul,
        None,
    );
    let image = images::raster_from_data(&ii, Data::new_copy(&map[offset..]), stride as usize)?;
    Some(Frame {
        image,
        gl: None,
        _sample: None,
    })
}
