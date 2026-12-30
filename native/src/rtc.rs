//! WebRTC on GStreamer `webrtcbin` (react-native-webrtc, §11.10).
//!
//! The JS module `WebRTCModule` (src/modules/builtin/webrtc.js) keeps react-native-webrtc's model
//! (track, stream, transceiver and channel ids, their events). This file has the media:
//!
//! - **Tracks.** A local track is a capture pipeline (`<camera> ! decodebin ! videoconvert !
//!   I420 ! appsink`, or `<microphone> ! audioconvert ! S16 ! appsink`). A remote track ends in
//!   the same appsink in its peer's pipeline. The appsink hands each buffer to the track's
//!   outputs: `appsrc` elements of the senders and the views. A disabled track gives black
//!   frames or silence, as a browser sends. Remote audio also plays (autoaudiosink).
//! - **Peers.** One pipeline with `webrtcbin` (max-bundle). A sender is `appsrc ! VP8 or Opus !
//!   RTP payloader` on a `sink_%u` pad. A received pad goes to `decodebin` and its track.
//! - **Views.** A Video node with the source `webrtc://<track>` runs `appsrc ! convert !
//!   appsink` (video_gst.rs) and is one more output of the track.
//! - **Events** (ICE candidates, states, data channel messages, the results of the async calls)
//!   go to JS as JSON through the render thread's event batch (`EV_RTC`).
//!
//! Pipelines are not joined by clock: each `appsrc` stamps the buffers it gets on its own clock.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use gst::glib;
use gst::prelude::*;
use gst_webrtc::{
    WebRTCDataChannel, WebRTCDataChannelState, WebRTCICEConnectionState, WebRTCICEGatheringState,
    WebRTCPeerConnectionState, WebRTCRTPTransceiver, WebRTCRTPTransceiverDirection, WebRTCSDPType,
    WebRTCSessionDescription, WebRTCSignalingState,
};
use napi_derive::napi;
use serde_json::{json, Value};

pub const URI_PREFIX: &str = "webrtc://";

const VP8_PT: u32 = 96;
const OPUS_PT: u32 = 111;

fn next_id() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Send an event to JS (`EV_RTC`).
fn emit(value: Value) {
    let _ = crate::send(crate::render::Msg::Rtc(value.to_string()));
}

fn result(req: u32, value: Result<Value, String>) {
    emit(match value {
        Ok(v) => json!({ "ev": "result", "req": req, "ok": true, "value": v }),
        Err(e) => json!({ "ev": "result", "req": req, "ok": false, "error": e }),
    })
}

/// GStreamer is started on first use (here, or by the video or camera module).
fn init() -> Result<(), String> {
    crate::os::gst_init().map_err(|e| format!("GStreamer: {e}"))
}

fn element(factory: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(factory)
        .build()
        .map_err(|_| format!("GStreamer element '{factory}' is missing"))
}

fn bin(description: &str) -> Result<gst::Bin, String> {
    gst::parse::bin_from_description(description, true).map_err(|e| e.to_string())
}

/// Stop a pipeline off the caller's thread: a state change to Null waits for streaming threads.
fn dispose(pipeline: gst::Pipeline) {
    std::thread::spawn(move || {
        let _ = pipeline.set_state(gst::State::Null);
    });
}

// ---------------------------------------------------------------------------------------------
// Tracks

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Audio,
    Video,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Audio => "audio",
            Kind::Video => "video",
        }
    }
}

/// Where the buffers of a track go: sender and view `appsrc`s.
struct Outputs {
    kind: Kind,
    enabled: AtomicBool,
    sinks: Mutex<Vec<(u32, gst_app::AppSrc)>>,
    /// A black frame or silence of the current caps, for a disabled track.
    blank: Mutex<Option<(gst::Caps, gst::Buffer)>>,
    /// The playback volume element of remote audio.
    volume: Mutex<Option<gst::Element>>,
    /// JS readers of an audio track's PCM (`rtc_track_read`, MediaStreamTrackProcessor).
    readers: Mutex<Vec<(u32, Arc<PcmFn>)>>,
}

/// One block of an audio track's samples: interleaved S16LE.
#[napi(object)]
pub struct PcmChunk {
    pub data: napi::bindgen_prelude::Buffer,
    pub sample_rate: u32,
    pub channels: u32,
}

/// Gets each block. Not weak: a reader keeps the app thread's loop alive until it stops.
pub type PcmFn = napi::threadsafe_function::ThreadsafeFunction<
    PcmChunk,
    napi::bindgen_prelude::Unknown<'static>,
    PcmChunk,
    napi::Status,
    false,
>;

impl Outputs {
    fn new(kind: Kind) -> Arc<Self> {
        Arc::new(Self {
            kind,
            enabled: AtomicBool::new(true),
            sinks: Mutex::default(),
            blank: Mutex::default(),
            volume: Mutex::default(),
            readers: Mutex::default(),
        })
    }

    fn push(&self, sample: &gst::Sample) {
        let (Some(buffer), Some(caps)) = (sample.buffer_owned(), sample.caps_owned()) else {
            return;
        };
        let buffer = if self.enabled.load(Ordering::Relaxed) {
            buffer
        } else {
            match self.blank(&caps, &buffer) {
                Some(b) => b,
                None => return,
            }
        };
        self.read(&caps, &buffer);
        let sinks = self.sinks.lock().unwrap();
        for (_, src) in sinks.iter() {
            if src.caps().as_ref() != Some(&caps) {
                src.set_caps(Some(&caps));
            }
            // A shallow copy (the memory is shared). Each appsrc stamps it on its own clock.
            let mut b = buffer.copy();
            {
                let b = b.make_mut();
                b.set_pts(gst::ClockTime::NONE);
                b.set_dts(gst::ClockTime::NONE);
            }
            let _ = src.push_buffer(b);
        }
    }

    /// Send an audio block to the JS readers.
    fn read(&self, caps: &gst::Caps, buffer: &gst::Buffer) {
        if self.kind != Kind::Audio {
            return;
        }
        let readers = self.readers.lock().unwrap();
        if readers.is_empty() {
            return;
        }
        let Some(s) = caps.structure(0) else {
            return;
        };
        let sample_rate = s.get::<i32>("rate").unwrap_or(48000) as u32;
        let channels = s.get::<i32>("channels").unwrap_or(1) as u32;
        let Ok(map) = buffer.map_readable() else {
            return;
        };
        for (_, f) in readers.iter() {
            let chunk = PcmChunk {
                data: map.as_slice().to_vec().into(),
                sample_rate,
                channels,
            };
            f.call(
                chunk,
                napi::threadsafe_function::ThreadsafeFunctionCallMode::NonBlocking,
            );
        }
    }

    fn blank(&self, caps: &gst::Caps, like: &gst::Buffer) -> Option<gst::Buffer> {
        let mut cache = self.blank.lock().unwrap();
        if let Some((c, b)) = cache.as_ref() {
            if c == caps && b.size() == like.size() {
                return Some(b.clone());
            }
        }
        let mut data = vec![0u8; like.size()];
        if self.kind == Kind::Video {
            // I420: Y 16 (black), U and V 128.
            let info = gst_video::VideoInfo::from_caps(caps).ok()?;
            let offsets = info.offset();
            let y_end = *offsets.get(1).unwrap_or(&data.len());
            data[..y_end].fill(16);
            data[y_end..].fill(128);
        }
        let b = gst::Buffer::from_mut_slice(data);
        *cache = Some((caps.clone(), b.clone()));
        Some(b)
    }

    fn add(&self, src: gst_app::AppSrc) -> u32 {
        let id = next_id();
        self.sinks.lock().unwrap().push((id, src));
        id
    }

    fn remove(&self, id: u32) {
        self.sinks.lock().unwrap().retain(|(i, _)| *i != id);
    }
}

struct Track {
    outputs: Arc<Outputs>,
    /// The capture pipeline of a local track.
    capture: Option<gst::Pipeline>,
}

fn tracks() -> &'static Mutex<HashMap<u32, Track>> {
    static TRACKS: OnceLock<Mutex<HashMap<u32, Track>>> = OnceLock::new();
    TRACKS.get_or_init(Mutex::default)
}

fn outputs_of(track: u32) -> Option<Arc<Outputs>> {
    tracks()
        .lock()
        .unwrap()
        .get(&track)
        .map(|t| t.outputs.clone())
}

/// The appsink that feeds a track's outputs.
fn track_sink(outputs: &Arc<Outputs>, sink: &gst_app::AppSink) {
    sink.set_property("sync", false);
    sink.set_max_buffers(2);
    sink.set_drop(true);
    let outputs = Arc::downgrade(outputs);
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                match outputs.upgrade() {
                    Some(o) => o.push(&sample),
                    None => return Err(gst::FlowError::Flushing),
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
}

/// The microphones GStreamer sees.
fn audio_devices() -> Vec<gst::Device> {
    let monitor = gst::DeviceMonitor::new();
    monitor.add_filter(Some("Audio/Source"), None);
    if monitor.start().is_err() {
        return Vec::new();
    }
    let devices = monitor.devices().into_iter().collect();
    monitor.stop();
    devices
}

/// A number from a constraint: `640`, `{ ideal: 640 }`, `{ exact: 640 }`, `{ max: 640 }`...
fn constraint(c: &Value, key: &str) -> Option<f64> {
    let v = c.get(key)?;
    v.as_f64().or_else(|| {
        ["exact", "ideal", "max", "min"]
            .iter()
            .find_map(|k| v.get(k).and_then(Value::as_f64))
    })
}

fn constraint_str(c: &Value, key: &str) -> Option<String> {
    let v = c.get(key)?;
    v.as_str().map(str::to_string).or_else(|| {
        ["exact", "ideal"]
            .iter()
            .find_map(|k| v.get(k)?.as_str().map(str::to_string))
    })
}

/// Start a local track. `constraints` is `true` or a MediaTrackConstraints object.
fn capture(kind: Kind, constraints: &Value) -> Result<(u32, Value), String> {
    let outputs = Outputs::new(kind);
    let pipeline = gst::Pipeline::new();
    let fake = crate::camera::fake_media();
    let mut settings = json!({});
    let tail = match kind {
        Kind::Video => {
            let device = constraint_str(constraints, "deviceId").unwrap_or_default();
            let source = crate::camera::source(&device)?;
            let width = constraint(constraints, "width");
            let height = constraint(constraints, "height");
            let rate = constraint(constraints, "frameRate")
                .unwrap_or(30.0)
                .clamp(1.0, 60.0);
            let mut caps = format!("video/x-raw,format=I420,framerate={}/1", rate.round());
            if let Some(w) = width {
                caps += &format!(",width={}", (w.round() as i64).max(2) & !1);
            }
            if let Some(h) = height {
                caps += &format!(",height={}", (h.round() as i64).max(2) & !1);
            }
            settings = json!({
                "deviceId": if device.is_empty() { "default".into() } else { device },
                "frameRate": rate,
                "width": width,
                "height": height,
                "facingMode": "user",
            });
            let tail = bin(&format!(
                "videoconvert ! videoscale ! videorate drop-only=true ! {caps} ! \
                 appsink name=out"
            ))?;
            // Cameras give raw video or MJPEG: decodebin passes raw video on as it is.
            let decode = element("decodebin")?;
            pipeline
                .add_many([&source, &decode, tail.upcast_ref()])
                .map_err(|e| e.to_string())?;
            source.link(&decode).map_err(|e| e.to_string())?;
            let sink_pad = tail.static_pad("sink").ok_or("no sink pad")?;
            decode.connect_pad_added(move |_, pad| {
                let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
                let video = caps
                    .structure(0)
                    .is_some_and(|s| s.name().starts_with("video/"));
                if video && !sink_pad.is_linked() {
                    let _ = pad.link(&sink_pad);
                }
            });
            tail
        }
        Kind::Audio => {
            let source = if fake {
                // Chromium's fake microphone beeps; a quiet tone here.
                gst::ElementFactory::make("audiotestsrc")
                    .property("is-live", true)
                    .property("freq", 440.0f64)
                    .property("volume", 0.1f64)
                    .build()
                    .map_err(|e| e.to_string())?
            } else {
                let device = constraint_str(constraints, "deviceId").unwrap_or_default();
                let devices = audio_devices();
                let found = devices
                    .iter()
                    .find(|d| {
                        device.is_empty() || device == "default" || d.display_name() == device
                    })
                    .ok_or("no microphone")?;
                found.create_element(None).map_err(|e| e.to_string())?
            };
            // The rate and channels asked for (the encoder resamples for the peer).
            let rate = constraint(constraints, "sampleRate")
                .map_or(48000, |r| r.round() as i64)
                .clamp(8000, 48000);
            let channels = constraint(constraints, "channelCount")
                .map_or(1, |c| c.round() as i64)
                .clamp(1, 2);
            settings = json!({
                "deviceId": constraint_str(constraints, "deviceId").unwrap_or("default".into()),
                "sampleRate": rate,
                "channelCount": channels,
                "sampleSize": 16,
            });
            let tail = bin(&format!(
                "audioconvert ! audioresample ! \
                 audio/x-raw,format=S16LE,rate={rate},channels={channels},layout=interleaved ! \
                 appsink name=out"
            ))?;
            pipeline
                .add_many([&source, tail.upcast_ref()])
                .map_err(|e| e.to_string())?;
            source.link(&tail).map_err(|e| e.to_string())?;
            tail
        }
    };
    let sink = tail
        .by_name("out")
        .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
        .ok_or("no appsink")?;
    track_sink(&outputs, &sink);
    let id = next_id();
    watch_bus(&pipeline, move |msg| {
        if let gst::MessageView::Error(e) = msg.view() {
            eprintln!("[lintel] webrtc track {id}: {}", e.error());
            emit(json!({ "ev": "ended", "track": id }));
        }
    });
    if let Err(e) = pipeline.set_state(gst::State::Playing) {
        let _ = pipeline.set_state(gst::State::Null);
        return Err(format!("cannot start the {}: {e}", kind.name()));
    }
    tracks().lock().unwrap().insert(
        id,
        Track {
            outputs,
            capture: Some(pipeline),
        },
    );
    Ok((id, settings))
}

/// Call `f` for each message of the pipeline's bus, on the thread that posts it (GLib's default
/// main context does not run in the addon). `f` must be quick: it only logs and queues events.
fn watch_bus(pipeline: &gst::Pipeline, f: impl Fn(&gst::Message) + Send + Sync + 'static) {
    if let Some(bus) = pipeline.bus() {
        bus.set_sync_handler(move |_, msg| {
            f(msg);
            gst::BusSyncReply::Drop
        });
    }
}

/// The `appsrc` that a sender or a view reads a track from.
fn track_source() -> Result<gst_app::AppSrc, String> {
    let src = gst_app::AppSrc::builder()
        .is_live(true)
        .format(gst::Format::Time)
        .do_timestamp(true)
        .max_buffers(2)
        .leaky_type(gst_app::AppLeakyType::Downstream)
        .build();
    Ok(src)
}

/// A view of a track (video_gst.rs, `webrtc://<track>`): its source element and the handle
/// that disconnects it.
pub struct View {
    outputs: Weak<Outputs>,
    id: u32,
}

impl Drop for View {
    fn drop(&mut self) {
        if let Some(o) = self.outputs.upgrade() {
            o.remove(self.id);
        }
    }
}

pub fn view(uri: &str) -> Result<(gst::Element, View), String> {
    let track: u32 = uri
        .strip_prefix(URI_PREFIX)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("bad WebRTC track uri '{uri}'"))?;
    let outputs = outputs_of(track).ok_or_else(|| format!("no WebRTC track {track}"))?;
    let src = track_source()?;
    let id = outputs.add(src.clone());
    Ok((
        src.upcast(),
        View {
            outputs: Arc::downgrade(&outputs),
            id,
        },
    ))
}

// ---------------------------------------------------------------------------------------------
// Peers

struct Sender {
    /// The track it sends (none after `replaceTrack(null)`), and its output to `src`.
    track: Option<(u32, u32)>,
    src: gst_app::AppSrc,
    ssrc: u32,
    branch: gst::Bin,
    pad: gst::Pad,
}

struct Trx {
    gst: WebRTCRTPTransceiver,
    kind: Kind,
    /// The track of what this transceiver receives (it exists from the start, as in libwebrtc).
    remote: u32,
    sender: Option<Sender>,
}

struct Channel {
    dc: WebRTCDataChannel,
}

#[derive(Default)]
struct PeerState {
    trx: Vec<Trx>,
    channels: HashMap<u32, Channel>,
    closed: bool,
}

struct Peer {
    id: u32,
    pipeline: gst::Pipeline,
    webrtc: gst::Element,
    state: Mutex<PeerState>,
}

fn peers() -> &'static Mutex<HashMap<u32, Arc<Peer>>> {
    static PEERS: OnceLock<Mutex<HashMap<u32, Arc<Peer>>>> = OnceLock::new();
    PEERS.get_or_init(Mutex::default)
}

fn peer(id: u32) -> Result<Arc<Peer>, String> {
    peers()
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or_else(|| format!("no peer connection {id}"))
}

fn direction_name(d: WebRTCRTPTransceiverDirection) -> Value {
    match d {
        WebRTCRTPTransceiverDirection::Sendrecv => "sendrecv".into(),
        WebRTCRTPTransceiverDirection::Sendonly => "sendonly".into(),
        WebRTCRTPTransceiverDirection::Recvonly => "recvonly".into(),
        WebRTCRTPTransceiverDirection::Inactive => "inactive".into(),
        _ => Value::Null,
    }
}

fn direction_of(name: &str) -> WebRTCRTPTransceiverDirection {
    match name {
        "sendonly" => WebRTCRTPTransceiverDirection::Sendonly,
        "recvonly" => WebRTCRTPTransceiverDirection::Recvonly,
        "inactive" => WebRTCRTPTransceiverDirection::Inactive,
        _ => WebRTCRTPTransceiverDirection::Sendrecv,
    }
}

fn kind_of(t: &WebRTCRTPTransceiver) -> Option<Kind> {
    match t.kind() {
        gst_webrtc::WebRTCKind::Audio => Some(Kind::Audio),
        gst_webrtc::WebRTCKind::Video => Some(Kind::Video),
        _ => {
            // Before negotiation the kind comes from the codec preferences.
            let caps = t.codec_preferences()?;
            match caps.structure(0)?.get::<&str>("media").ok()? {
                "audio" => Some(Kind::Audio),
                "video" => Some(Kind::Video),
                _ => None,
            }
        }
    }
}

/// The RTP caps of a sender. With `ssrc`, webrtcbin writes the `a=ssrc` lines, and with them the
/// `msid` (the stream id), into the offer before the encoder has made its first buffer.
fn rtp_caps(kind: Kind, pt: u32, ssrc: Option<u32>) -> gst::Caps {
    let mut caps = match kind {
        Kind::Video => gst::Caps::builder("application/x-rtp")
            .field("media", "video")
            .field("encoding-name", "VP8")
            .field("payload", pt as i32)
            .field("clock-rate", 90000i32)
            .build(),
        Kind::Audio => gst::Caps::builder("application/x-rtp")
            .field("media", "audio")
            .field("encoding-name", "OPUS")
            .field("payload", pt as i32)
            .field("clock-rate", 48000i32)
            .field("encoding-params", "2")
            .build(),
    };
    if let Some(ssrc) = ssrc {
        caps.make_mut().set("ssrc", ssrc);
    }
    caps
}

impl Peer {
    fn new(id: u32, config: &Value) -> Result<Arc<Self>, String> {
        let pipeline = gst::Pipeline::new();
        let webrtc = gst::ElementFactory::make("webrtcbin")
            .property_from_str("bundle-policy", "max-bundle")
            .build()
            .map_err(|_| "GStreamer element 'webrtcbin' is missing".to_string())?;
        for server in config["iceServers"].as_array().into_iter().flatten() {
            let urls: Vec<&str> = match &server["urls"] {
                Value::String(s) => vec![s.as_str()],
                Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
                _ => server["url"].as_str().into_iter().collect(),
            };
            for url in urls {
                if let Some(rest) = url.strip_prefix("stun:") {
                    // webrtcbin takes one STUN server.
                    if webrtc.property::<Option<String>>("stun-server").is_none() {
                        webrtc.set_property("stun-server", format!("stun://{rest}"));
                    }
                } else if let Some((scheme, rest)) = url.split_once(':') {
                    if scheme == "turn" || scheme == "turns" {
                        let user = uri_escape(server["username"].as_str().unwrap_or(""));
                        let pass = uri_escape(server["credential"].as_str().unwrap_or(""));
                        let host = rest.split('?').next().unwrap_or(rest);
                        let _ = webrtc.emit_by_name::<bool>(
                            "add-turn-server",
                            &[&format!("{scheme}://{user}:{pass}@{host}")],
                        );
                    }
                }
            }
        }
        if config["iceTransportPolicy"].as_str() == Some("relay") {
            webrtc.set_property_from_str("ice-transport-policy", "relay");
        }
        pipeline.add(&webrtc).map_err(|e| e.to_string())?;
        let peer = Arc::new(Self {
            id,
            pipeline,
            webrtc,
            state: Mutex::default(),
        });
        peer.connect_signals();
        watch_bus(&peer.pipeline, move |msg| {
            if let gst::MessageView::Error(e) = msg.view() {
                eprintln!("[lintel] webrtc peer {id}: {}", e.error());
            }
        });
        peer.pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| e.to_string())?;
        Ok(peer)
    }

    fn connect_signals(self: &Arc<Self>) {
        let id = self.id;
        self.webrtc.connect("on-ice-candidate", false, move |args| {
            let mline = args[1].get::<u32>().unwrap_or(0);
            let candidate = args[2].get::<String>().unwrap_or_default();
            emit(json!({ "ev": "ice", "pc": id, "mline": mline, "candidate": candidate }));
            None
        });
        for prop in [
            "connection-state",
            "ice-connection-state",
            "ice-gathering-state",
            "signaling-state",
        ] {
            self.webrtc.connect_notify(Some(prop), move |e, _| {
                emit(json!({ "ev": "state", "pc": id, "states": states(e) }));
            });
        }
        let weak = Arc::downgrade(self);
        self.webrtc.connect("on-data-channel", false, move |args| {
            let dc = args[1].get::<WebRTCDataChannel>().ok()?;
            let peer = weak.upgrade()?;
            let ch = peer.add_channel(dc.clone());
            emit(json!({ "ev": "datachannel", "pc": id, "channel": channel_info(ch, &dc) }));
            None
        });
        let weak = Arc::downgrade(self);
        self.webrtc.connect_pad_added(move |_, pad| {
            if pad.direction() != gst::PadDirection::Src {
                return;
            }
            if let Some(peer) = weak.upgrade() {
                if let Err(e) = peer.receive(pad) {
                    eprintln!("[lintel] webrtc peer {id}: cannot receive: {e}");
                }
            }
        });
    }

    /// A received RTP pad: decode it into its transceiver's track.
    fn receive(self: &Arc<Self>, pad: &gst::Pad) -> Result<(), String> {
        let trx: WebRTCRTPTransceiver = pad.property("transceiver");
        let (remote, kind) = {
            let mut st = self.state.lock().unwrap();
            let i = self.index_of(&mut st, &trx);
            (st.trx[i].remote, st.trx[i].kind)
        };
        let outputs = outputs_of(remote).ok_or("no remote track")?;
        let decode = element("decodebin")?;
        self.pipeline.add(&decode).map_err(|e| e.to_string())?;
        decode.sync_state_with_parent().map_err(|e| e.to_string())?;
        pad.link(&decode.static_pad("sink").ok_or("no decodebin pad")?)
            .map_err(|e| format!("{e:?}"))?;
        let pipeline = self.pipeline.downgrade();
        decode.connect_pad_added(move |_, pad| {
            let Some(pipeline) = pipeline.upgrade() else {
                return;
            };
            let tail = match kind {
                Kind::Video => bin("videoconvert ! video/x-raw,format=I420 ! appsink name=out"),
                Kind::Audio => {
                    let sink = std::env::var("LINTEL_AUDIO_SINK")
                        .unwrap_or_else(|_| "autoaudiosink".into());
                    bin(&format!(
                        "audioconvert ! audioresample ! volume name=volume ! {sink}"
                    ))
                }
            };
            let tail = match tail {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("[lintel] webrtc: {e}");
                    return;
                }
            };
            if let Some(sink) = tail
                .by_name("out")
                .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
            {
                track_sink(&outputs, &sink);
            }
            if let Some(volume) = tail.by_name("volume") {
                volume.set_property("mute", !outputs.enabled.load(Ordering::Relaxed));
                *outputs.volume.lock().unwrap() = Some(volume);
            }
            let _ = pipeline.add(&tail);
            let _ = tail.sync_state_with_parent();
            if let Some(sink) = tail.static_pad("sink") {
                let _ = pad.link(&sink);
            }
        });
        Ok(())
    }

    /// The index of a webrtcbin transceiver in our list; a new one (from a remote offer) is added
    /// with its remote track.
    fn index_of(&self, st: &mut PeerState, trx: &WebRTCRTPTransceiver) -> usize {
        if let Some(i) = st.trx.iter().position(|t| &t.gst == trx) {
            return i;
        }
        let kind = kind_of(trx).unwrap_or(Kind::Video);
        st.trx.push(Trx {
            gst: trx.clone(),
            kind,
            remote: remote_track(kind),
            sender: None,
        });
        st.trx.len() - 1
    }

    /// Add the transceivers webrtcbin made (a remote offer) to our list.
    fn sync_transceivers(&self) {
        // `get-transceivers` gives a GArray, which the bindings do not read: one at a time.
        let mut list = Vec::new();
        for i in 0i32.. {
            match self
                .webrtc
                .emit_by_name::<Option<WebRTCRTPTransceiver>>("get-transceiver", &[&i])
            {
                Some(t) => list.push(t),
                None => break,
            }
        }
        let mut st = self.state.lock().unwrap();
        for t in list {
            if kind_of(&t).is_some() {
                self.index_of(&mut st, &t);
            }
        }
    }

    fn transceivers(&self) -> Value {
        let st = self.state.lock().unwrap();
        Value::Array(
            st.trx
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let mline = t.gst.mlineindex();
                    json!({
                        "index": i,
                        "kind": t.kind.name(),
                        "mid": t.gst.mid().map(|m| m.to_string()),
                        "mline": if mline == u32::MAX { Value::Null } else { mline.into() },
                        "direction": direction_name(t.gst.direction()),
                        "currentDirection": direction_name(t.gst.current_direction()),
                        "remoteTrack": t.remote,
                        "senderTrack": t.sender.as_ref().and_then(|s| s.track).map(|(t, _)| t),
                    })
                })
                .collect(),
        )
    }

    /// Send a track: on transceiver `index` (reuse), or on a new one.
    fn add_sender(&self, track: u32, index: Option<usize>, msid: &str) -> Result<usize, String> {
        let outputs = outputs_of(track).ok_or_else(|| format!("no track {track}"))?;
        let kind = outputs.kind;
        let pt = match kind {
            Kind::Video => VP8_PT,
            Kind::Audio => OPUS_PT,
        };
        let encode = match kind {
            Kind::Video => format!(
                "queue max-size-buffers=2 leaky=downstream ! videoconvert ! \
                 vp8enc deadline=1 cpu-used=8 threads=4 lag-in-frames=0 end-usage=cbr \
                 target-bitrate=1500000 keyframe-max-dist=60 error-resilient=default ! \
                 rtpvp8pay name=pay pt={pt} mtu=1200 picture-id-mode=15-bit ! \
                 capsfilter name=caps"
            ),
            Kind::Audio => format!(
                "queue ! audioconvert ! audioresample ! opusenc ! \
                 rtpopuspay name=pay pt={pt} ! capsfilter name=caps"
            ),
        };
        let branch = bin(&encode)?;
        let ssrc = glib::random_int();
        branch
            .by_name("pay")
            .ok_or("no payloader")?
            .set_property("ssrc", ssrc);
        branch
            .by_name("caps")
            .ok_or("no capsfilter")?
            .set_property("caps", rtp_caps(kind, pt, Some(ssrc)));
        let src = track_source()?;
        branch.add(&src).map_err(|e| e.to_string())?;
        let first = branch
            .static_pad("sink")
            .and_then(|ghost| ghost.downcast::<gst::GhostPad>().ok())
            .ok_or("no branch input")?;
        let target = first.target().ok_or("no branch target")?;
        first
            .set_target(None::<&gst::Pad>)
            .map_err(|e| e.to_string())?;
        branch.remove_pad(&first).map_err(|e| e.to_string())?;
        src.static_pad("src")
            .ok_or("no appsrc pad")?
            .link(&target)
            .map_err(|e| format!("{e:?}"))?;
        self.pipeline.add(&branch).map_err(|e| e.to_string())?;

        let mline = index.map(|i| self.state.lock().unwrap().trx[i].gst.mlineindex());
        let pad_name = match mline {
            Some(m) if m != u32::MAX => format!("sink_{m}"),
            _ => "sink_%u".to_string(),
        };
        let pad = self
            .webrtc
            .request_pad_simple(&pad_name)
            .ok_or("webrtcbin gave no sink pad")?;
        if !msid.is_empty() {
            // The stream id of the track in the SDP (`a=msid`): the remote side's `track` event
            // gives the track in that stream.
            pad.set_property("msid", msid);
        }
        let trx: WebRTCRTPTransceiver = pad.property("transceiver");
        trx.set_codec_preferences(Some(&rtp_caps(kind, pt, Some(ssrc))));
        if let Some(i) = index {
            let reused = self.state.lock().unwrap().trx[i].gst.clone();
            if reused.direction() == WebRTCRTPTransceiverDirection::Recvonly {
                reused.set_direction(WebRTCRTPTransceiverDirection::Sendrecv);
            }
        } else {
            trx.set_direction(WebRTCRTPTransceiverDirection::Sendrecv);
        }
        branch
            .static_pad("src")
            .ok_or("no branch output")?
            .link(&pad)
            .map_err(|e| format!("{e:?}"))?;
        branch.sync_state_with_parent().map_err(|e| e.to_string())?;
        let output = outputs.add(src.clone());
        let mut st = self.state.lock().unwrap();
        let i = self.index_of(&mut st, &trx);
        st.trx[i].kind = kind;
        st.trx[i].sender = Some(Sender {
            track: Some((track, output)),
            src,
            ssrc,
            branch,
            pad,
        });
        Ok(i)
    }

    /// replaceTrack: the sender reads another track (of its kind), or nothing. No renegotiation.
    fn replace_track(&self, index: usize, track: Option<u32>) -> Result<(), String> {
        let new = match track {
            Some(t) => Some((t, outputs_of(t).ok_or_else(|| format!("no track {t}"))?)),
            None => None,
        };
        let mut st = self.state.lock().unwrap();
        let trx = st.trx.get_mut(index).ok_or("no transceiver")?;
        if let Some((_, o)) = &new {
            if o.kind != trx.kind {
                return Err(format!("the sender sends {}", trx.kind.name()));
            }
        }
        let sender = trx.sender.as_mut().ok_or("the transceiver has no sender")?;
        if let Some((old, output)) = sender.track.take() {
            if let Some(o) = outputs_of(old) {
                o.remove(output);
            }
        }
        sender.track = new.map(|(t, o)| (t, o.add(sender.src.clone())));
        Ok(())
    }

    fn remove_sender(&self, index: usize) {
        let (sender, trx) = {
            let mut st = self.state.lock().unwrap();
            let Some(t) = st.trx.get_mut(index) else {
                return;
            };
            (t.sender.take(), t.gst.clone())
        };
        let Some(s) = sender else { return };
        let d = match trx.direction() {
            WebRTCRTPTransceiverDirection::Sendrecv => WebRTCRTPTransceiverDirection::Recvonly,
            _ => WebRTCRTPTransceiverDirection::Inactive,
        };
        trx.set_direction(d);
        if let Some((track, output)) = s.track {
            if let Some(o) = outputs_of(track) {
                o.remove(output);
            }
        }
        // The transceiver stays (its m-line too); the pad and the branch go.
        let _ = s.branch.set_state(gst::State::Null);
        let _ = self.pipeline.remove(&s.branch);
        self.webrtc.release_request_pad(&s.pad);
    }

    fn add_transceiver(&self, kind: Kind, direction: &str) -> Result<usize, String> {
        let pt = match kind {
            Kind::Video => VP8_PT,
            Kind::Audio => OPUS_PT,
        };
        let trx = self.webrtc.emit_by_name::<WebRTCRTPTransceiver>(
            "add-transceiver",
            &[&direction_of(direction), &rtp_caps(kind, pt, None)],
        );
        let mut st = self.state.lock().unwrap();
        let i = self.index_of(&mut st, &trx);
        st.trx[i].kind = kind;
        Ok(i)
    }

    /// After a remote offer: send with the payload types the offer gave our codecs.
    fn follow_payload_types(&self, sdp: &gst_sdp::SDPMessageRef) {
        // Collected first: no lock while webrtcbin and the branches are called.
        let senders: Vec<_> = {
            let st = self.state.lock().unwrap();
            st.trx
                .iter()
                .filter_map(|t| {
                    let s = t.sender.as_ref()?;
                    Some((t.gst.clone(), t.kind, s.branch.clone(), s.ssrc))
                })
                .collect()
        };
        for (trx, kind, branch, ssrc) in senders {
            let Some(media) = sdp.media(trx.mlineindex()) else {
                continue;
            };
            let want = match kind {
                Kind::Video => "VP8",
                Kind::Audio => "OPUS",
            };
            let pt = media
                .attributes()
                .filter(|a| a.key() == "rtpmap")
                .find_map(|a| {
                    let (pt, codec) = a.value()?.split_once(' ')?;
                    let name = codec.split('/').next()?;
                    name.eq_ignore_ascii_case(want)
                        .then(|| pt.parse::<u32>().ok())?
                });
            let Some(pt) = pt else { continue };
            if let Some(pay) = branch.by_name("pay") {
                if pay.property::<u32>("pt") != pt {
                    pay.set_property("pt", pt);
                    if let Some(caps) = branch.by_name("caps") {
                        caps.set_property("caps", rtp_caps(kind, pt, Some(ssrc)));
                    }
                    trx.set_codec_preferences(Some(&rtp_caps(kind, pt, Some(ssrc))));
                }
            }
        }
    }

    fn add_channel(&self, dc: WebRTCDataChannel) -> u32 {
        let ch = next_id();
        let pc = self.id;
        dc.connect_ready_state_notify(move |dc| {
            emit(json!({
                "ev": "channelState", "pc": pc, "channel": ch,
                "state": channel_state(dc.ready_state()), "id": dc.id(),
            }));
        });
        dc.connect_on_message_string(move |_, text| {
            emit(json!({
                "ev": "message", "pc": pc, "channel": ch, "type": "text",
                "data": text.unwrap_or(""),
            }));
        });
        dc.connect_on_message_data(move |_, data| {
            use base64::Engine;
            let data = data.map(|d| base64::engine::general_purpose::STANDARD.encode(d));
            emit(json!({
                "ev": "message", "pc": pc, "channel": ch, "type": "binary",
                "data": data.unwrap_or_default(),
            }));
        });
        self.state
            .lock()
            .unwrap()
            .channels
            .insert(ch, Channel { dc });
        ch
    }

    fn description(&self, local: bool) -> Value {
        let name = if local {
            "local-description"
        } else {
            "remote-description"
        };
        match self
            .webrtc
            .property::<Option<WebRTCSessionDescription>>(name)
        {
            Some(d) => json!({
                "type": sdp_type_name(d.type_()),
                "sdp": d.sdp().as_text().unwrap_or_default(),
            }),
            None => json!({ "type": null, "sdp": "" }),
        }
    }

    fn close(&self) {
        let (senders, closed) = {
            let mut st = self.state.lock().unwrap();
            let closed = std::mem::replace(&mut st.closed, true);
            let senders: Vec<Sender> = st.trx.iter_mut().filter_map(|t| t.sender.take()).collect();
            for t in &st.trx {
                tracks().lock().unwrap().remove(&t.remote);
            }
            st.channels.clear();
            (senders, closed)
        };
        if closed {
            return;
        }
        for (track, output) in senders.into_iter().filter_map(|s| s.track) {
            if let Some(o) = outputs_of(track) {
                o.remove(output);
            }
        }
        let id = self.id;
        let pipeline = self.pipeline.clone();
        std::thread::spawn(move || {
            let _ = pipeline.set_state(gst::State::Null);
            emit(json!({
                "ev": "state", "pc": id,
                "states": {
                    "connection": "closed", "ice": "closed",
                    "gathering": "complete", "signaling": "closed",
                },
            }));
        });
    }
}

/// Percent-encode all but the URI unreserved characters (a TURN user name or password in the
/// `turn://user:pass@host` form webrtcbin takes).
fn uri_escape(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn remote_track(kind: Kind) -> u32 {
    let id = next_id();
    tracks().lock().unwrap().insert(
        id,
        Track {
            outputs: Outputs::new(kind),
            capture: None,
        },
    );
    id
}

fn states(e: &gst::Element) -> Value {
    let conn = match e.property::<WebRTCPeerConnectionState>("connection-state") {
        WebRTCPeerConnectionState::Connecting => "connecting",
        WebRTCPeerConnectionState::Connected => "connected",
        WebRTCPeerConnectionState::Disconnected => "disconnected",
        WebRTCPeerConnectionState::Failed => "failed",
        WebRTCPeerConnectionState::Closed => "closed",
        _ => "new",
    };
    let ice = match e.property::<WebRTCICEConnectionState>("ice-connection-state") {
        WebRTCICEConnectionState::Checking => "checking",
        WebRTCICEConnectionState::Connected => "connected",
        WebRTCICEConnectionState::Completed => "completed",
        WebRTCICEConnectionState::Failed => "failed",
        WebRTCICEConnectionState::Disconnected => "disconnected",
        WebRTCICEConnectionState::Closed => "closed",
        _ => "new",
    };
    let gathering = match e.property::<WebRTCICEGatheringState>("ice-gathering-state") {
        WebRTCICEGatheringState::Gathering => "gathering",
        WebRTCICEGatheringState::Complete => "complete",
        _ => "new",
    };
    let signaling = match e.property::<WebRTCSignalingState>("signaling-state") {
        WebRTCSignalingState::HaveLocalOffer => "have-local-offer",
        WebRTCSignalingState::HaveRemoteOffer => "have-remote-offer",
        WebRTCSignalingState::HaveLocalPranswer => "have-local-pranswer",
        WebRTCSignalingState::HaveRemotePranswer => "have-remote-pranswer",
        WebRTCSignalingState::Closed => "closed",
        _ => "stable",
    };
    json!({ "connection": conn, "ice": ice, "gathering": gathering, "signaling": signaling })
}

fn sdp_type_name(t: WebRTCSDPType) -> &'static str {
    match t {
        WebRTCSDPType::Offer => "offer",
        WebRTCSDPType::Pranswer => "pranswer",
        WebRTCSDPType::Answer => "answer",
        _ => "rollback",
    }
}

fn sdp_type_of(name: &str) -> Result<WebRTCSDPType, String> {
    Ok(match name {
        "offer" => WebRTCSDPType::Offer,
        "pranswer" => WebRTCSDPType::Pranswer,
        "answer" => WebRTCSDPType::Answer,
        "rollback" => WebRTCSDPType::Rollback,
        _ => return Err(format!("bad session description type '{name}'")),
    })
}

fn channel_state(s: WebRTCDataChannelState) -> &'static str {
    match s {
        WebRTCDataChannelState::Open => "open",
        WebRTCDataChannelState::Closing => "closing",
        WebRTCDataChannelState::Closed => "closed",
        _ => "connecting",
    }
}

fn channel_info(ch: u32, dc: &WebRTCDataChannel) -> Value {
    json!({
        "reactTag": ch,
        "label": dc.label().map(|l| l.to_string()).unwrap_or_default(),
        "id": dc.id(),
        "ordered": dc.is_ordered(),
        "maxPacketLifeTime": dc.max_packet_lifetime(),
        "maxRetransmits": dc.max_retransmits(),
        "protocol": dc.protocol().map(|l| l.to_string()).unwrap_or_default(),
        "negotiated": dc.is_negotiated(),
        "readyState": channel_state(dc.ready_state()),
    })
}

/// The reply of a webrtcbin promise: an error, or the value of `field`.
fn reply<T: for<'a> glib::value::FromValue<'a>>(
    r: Result<Option<&gst::StructureRef>, gst::PromiseError>,
    field: &str,
) -> Result<Option<T>, String> {
    let s = r.map_err(|e| format!("{e:?}"))?;
    let Some(s) = s else { return Ok(None) };
    if let Ok(e) = s.get::<glib::Error>("error") {
        return Err(e.message().to_string());
    }
    if field.is_empty() {
        return Ok(None);
    }
    s.get::<T>(field).map(Some).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
// napi

fn napi_err(e: String) -> napi::Error {
    napi::Error::from_reason(e)
}

/// Start the local tracks of getUserMedia. `constraints` is JSON `{ audio, video }` (each
/// `true` or constraints). A kind with no device is left out (as Electron's generator ends up
/// without the device it lacks); it fails only when no track starts.
#[napi]
pub fn rtc_get_user_media(constraints: String) -> napi::Result<String> {
    init().map_err(napi_err)?;
    let c: Value = serde_json::from_str(&constraints).unwrap_or(Value::Null);
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for kind in [Kind::Audio, Kind::Video] {
        let k = &c[kind.name()];
        if k.is_null() || k == &Value::Bool(false) {
            continue;
        }
        match capture(kind, k) {
            Ok((id, settings)) => out.push(json!({
                "track": id, "kind": kind.name(), "settings": settings,
                "label": format!("{} {id}", kind.name()),
            })),
            Err(e) => errors.push(format!("{}: {e}", kind.name())),
        }
    }
    if out.is_empty() {
        return Err(napi_err(if errors.is_empty() {
            "nothing to capture".into()
        } else {
            errors.join("; ")
        }));
    }
    for e in errors {
        eprintln!("[lintel] getUserMedia: {e}");
    }
    Ok(Value::Array(out).to_string())
}

/// The media devices, as enumerateDevices gives them.
#[napi]
pub fn rtc_enumerate_devices() -> String {
    let _ = init();
    let mut out: Vec<Value> = crate::camera::devices()
        .into_iter()
        .map(|d| json!({ "deviceId": d.id, "groupId": "", "kind": "videoinput", "label": d.name }))
        .collect();
    if crate::camera::fake_media() {
        out.push(json!({ "deviceId": "fake_audio_0", "groupId": "", "kind": "audioinput", "label": "fake_audio_0" }));
    } else {
        for d in audio_devices() {
            let name = d.display_name().to_string();
            out.push(
                json!({ "deviceId": name, "groupId": "", "kind": "audioinput", "label": name }),
            );
        }
    }
    Value::Array(out).to_string()
}

/// Read the PCM of an audio track: `on_chunk` gets each block (S16LE, interleaved) until
/// `rtc_track_read_stop` with the returned id.
#[napi]
pub fn rtc_track_read(track: u32, on_chunk: PcmFn) -> napi::Result<u32> {
    let o = outputs_of(track).ok_or_else(|| napi_err(format!("no track {track}")))?;
    if o.kind != Kind::Audio {
        return Err(napi_err("only audio tracks can be read".into()));
    }
    let id = next_id();
    o.readers.lock().unwrap().push((id, Arc::new(on_chunk)));
    Ok(id)
}

#[napi]
pub fn rtc_track_read_stop(reader: u32) {
    for t in tracks().lock().unwrap().values() {
        t.outputs
            .readers
            .lock()
            .unwrap()
            .retain(|(id, _)| *id != reader);
    }
}

#[napi]
pub fn rtc_track_set_enabled(track: u32, enabled: bool) {
    if let Some(o) = outputs_of(track) {
        o.enabled.store(enabled, Ordering::Relaxed);
        if let Some(v) = o.volume.lock().unwrap().as_ref() {
            v.set_property("mute", !enabled);
        }
    }
}

#[napi]
pub fn rtc_track_set_volume(track: u32, volume: f64) {
    if let Some(o) = outputs_of(track) {
        if let Some(v) = o.volume.lock().unwrap().as_ref() {
            v.set_property("volume", volume.clamp(0.0, 10.0));
        }
    }
}

/// Stop a local track (its capture ends). Senders keep their transceivers.
#[napi]
pub fn rtc_track_release(track: u32) {
    let t = tracks().lock().unwrap().remove(&track);
    if let Some(Track {
        capture: Some(p), ..
    }) = t
    {
        dispose(p);
    }
}

#[napi]
pub fn rtc_peer_create(config: String) -> napi::Result<u32> {
    init().map_err(napi_err)?;
    let config: Value = serde_json::from_str(&config).unwrap_or(Value::Null);
    let id = next_id();
    let peer = Peer::new(id, &config).map_err(napi_err)?;
    peers().lock().unwrap().insert(id, peer);
    Ok(id)
}

#[napi]
pub fn rtc_peer_transceivers(pc: u32) -> napi::Result<String> {
    let p = peer(pc).map_err(napi_err)?;
    p.sync_transceivers();
    Ok(p.transceivers().to_string())
}

/// Send `track`: on transceiver `index` (≥ 0, reused), or on a new one, in stream `msid` (empty:
/// none). Gives the index.
#[napi]
pub fn rtc_peer_add_sender(pc: u32, track: u32, index: i32, msid: String) -> napi::Result<u32> {
    let p = peer(pc).map_err(napi_err)?;
    let index = usize::try_from(index).ok();
    Ok(p.add_sender(track, index, &msid).map_err(napi_err)? as u32)
}

#[napi]
pub fn rtc_peer_remove_sender(pc: u32, index: u32) -> napi::Result<()> {
    peer(pc).map_err(napi_err)?.remove_sender(index as usize);
    Ok(())
}

/// replaceTrack on the sender of transceiver `index`; track 0: none.
#[napi]
pub fn rtc_peer_replace_track(pc: u32, index: u32, track: u32) -> napi::Result<()> {
    let p = peer(pc).map_err(napi_err)?;
    let track = (track != 0).then_some(track);
    p.replace_track(index as usize, track).map_err(napi_err)
}

#[napi]
pub fn rtc_peer_add_transceiver(pc: u32, kind: String, direction: String) -> napi::Result<u32> {
    let p = peer(pc).map_err(napi_err)?;
    let kind = if kind == "audio" {
        Kind::Audio
    } else {
        Kind::Video
    };
    Ok(p.add_transceiver(kind, &direction).map_err(napi_err)? as u32)
}

#[napi]
pub fn rtc_peer_set_direction(pc: u32, index: u32, direction: String) -> napi::Result<()> {
    let p = peer(pc).map_err(napi_err)?;
    let st = p.state.lock().unwrap();
    if let Some(t) = st.trx.get(index as usize) {
        t.gst.set_direction(direction_of(&direction));
    }
    Ok(())
}

/// createOffer / createAnswer. The result event gives `{ type, sdp }`.
#[napi]
pub fn rtc_peer_create_description(pc: u32, req: u32, answer: bool) -> napi::Result<()> {
    let p = peer(pc).map_err(napi_err)?;
    let field = if answer { "answer" } else { "offer" };
    let promise = gst::Promise::with_change_func(move |r| {
        result(
            req,
            reply::<WebRTCSessionDescription>(r, field).and_then(|d| {
                let d = d.ok_or("webrtcbin gave no description")?;
                Ok(json!({
                    "type": sdp_type_name(d.type_()),
                    "sdp": d.sdp().as_text().map_err(|e| e.to_string())?,
                }))
            }),
        )
    });
    let signal = if answer {
        "create-answer"
    } else {
        "create-offer"
    };
    p.webrtc
        .emit_by_name::<()>(signal, &[&None::<gst::Structure>, &promise]);
    Ok(())
}

/// setLocalDescription / setRemoteDescription. The result event gives the description now in
/// place, and the transceivers.
#[napi]
pub fn rtc_peer_set_description(
    pc: u32,
    req: u32,
    remote: bool,
    kind: String,
    sdp: String,
) -> napi::Result<()> {
    let p = peer(pc).map_err(napi_err)?;
    let t = sdp_type_of(&kind).map_err(napi_err)?;
    let message = gst_sdp::SDPMessage::parse_buffer(sdp.as_bytes())
        .map_err(|_| napi_err("cannot parse the SDP".into()))?;
    if remote && t == WebRTCSDPType::Offer {
        p.follow_payload_types(&message);
    }
    let desc = WebRTCSessionDescription::new(t, message);
    let weak = Arc::downgrade(&p);
    let promise = gst::Promise::with_change_func(move |r| {
        let done = reply::<i32>(r, "").map(|_| {
            let Some(p) = weak.upgrade() else {
                return json!({});
            };
            p.sync_transceivers();
            json!({
                "local": p.description(true),
                "remote": p.description(false),
                "transceivers": p.transceivers(),
                "states": states(&p.webrtc),
            })
        });
        result(req, done);
    });
    let signal = if remote {
        "set-remote-description"
    } else {
        "set-local-description"
    };
    p.webrtc.emit_by_name::<()>(signal, &[&desc, &promise]);
    Ok(())
}

#[napi]
pub fn rtc_peer_add_ice_candidate(pc: u32, mline: u32, candidate: String) -> napi::Result<()> {
    let p = peer(pc).map_err(napi_err)?;
    p.webrtc
        .emit_by_name::<()>("add-ice-candidate", &[&mline, &candidate]);
    Ok(())
}

#[napi]
pub fn rtc_peer_description(pc: u32) -> napi::Result<String> {
    let p = peer(pc).map_err(napi_err)?;
    Ok(json!({ "local": p.description(true), "remote": p.description(false) }).to_string())
}

#[napi]
pub fn rtc_peer_close(pc: u32) {
    if let Ok(p) = peer(pc) {
        p.close();
    }
}

#[napi]
pub fn rtc_peer_dispose(pc: u32) {
    let p = peers().lock().unwrap().remove(&pc);
    if let Some(p) = p {
        p.close();
    }
}

/// createDataChannel. `init` is RTCDataChannelInit as JSON. Gives the channel info.
#[napi]
pub fn rtc_channel_create(pc: u32, label: String, init: String) -> napi::Result<String> {
    let p = peer(pc).map_err(napi_err)?;
    let init: Value = serde_json::from_str(&init).unwrap_or(Value::Null);
    let mut opts = gst::Structure::builder("options");
    if let Some(v) = init["ordered"].as_bool() {
        opts = opts.field("ordered", v);
    }
    if let Some(v) = init["maxPacketLifeTime"].as_i64() {
        opts = opts.field("max-packet-lifetime", v as i32);
    }
    if let Some(v) = init["maxRetransmits"].as_i64() {
        opts = opts.field("max-retransmits", v as i32);
    }
    if let Some(v) = init["protocol"].as_str() {
        opts = opts.field("protocol", v);
    }
    if let Some(v) = init["negotiated"].as_bool() {
        opts = opts.field("negotiated", v);
    }
    if let Some(v) = init["id"].as_i64() {
        opts = opts.field("id", v as i32);
    }
    let dc = p
        .webrtc
        .emit_by_name::<Option<WebRTCDataChannel>>(
            "create-data-channel",
            &[&label, &Some(opts.build())],
        )
        .ok_or_else(|| napi_err("webrtcbin made no data channel".into()))?;
    let ch = p.add_channel(dc.clone());
    Ok(channel_info(ch, &dc).to_string())
}

fn channel(pc: u32, ch: u32) -> Option<WebRTCDataChannel> {
    let p = peer(pc).ok()?;
    let st = p.state.lock().unwrap();
    st.channels.get(&ch).map(|c| c.dc.clone())
}

/// Send text, or binary data given as base64.
#[napi]
pub fn rtc_channel_send(pc: u32, ch: u32, data: String, binary: bool) -> napi::Result<()> {
    let dc = channel(pc, ch).ok_or_else(|| napi_err(format!("no data channel {ch}")))?;
    // send_*_full (which report errors) are GStreamer 1.22; the addon builds against 1.20, so
    // check the state that they would refuse, then use the 1.20 calls.
    if dc.ready_state() != gst_webrtc::WebRTCDataChannelState::Open {
        return Err(napi_err(format!("data channel {ch} is not open")));
    }
    if binary {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|e| napi_err(e.to_string()))?;
        dc.send_data(Some(&glib::Bytes::from_owned(bytes)));
    } else {
        dc.send_string(Some(&data));
    }
    Ok(())
}

#[napi]
pub fn rtc_channel_close(pc: u32, ch: u32) {
    if let Some(dc) = channel(pc, ch) {
        dc.close();
    }
}

#[napi]
pub fn rtc_channel_dispose(pc: u32, ch: u32) {
    if let Ok(p) = peer(pc) {
        p.state.lock().unwrap().channels.remove(&ch);
    }
}
