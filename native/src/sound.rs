//! Sound playback (react-native-sound, `src/compat/sound.js`, §6) on GStreamer `playbin`,
//! audio only.
//!
//! Each sound is one pipeline. Loading waits for preroll on a libuv worker (`SoundLoadTask`).
//! The bus sync handler sends end-of-stream and errors to one control thread, which loops a
//! sound (a seek to 0) or tells JS that it ended (`sound_set_handler`). Calls from JS change
//! the pipeline at once; GStreamer's state changes are thread-safe.

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};

use gst::prelude::*;
use napi::bindgen_prelude::Unknown;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{Error, Result};
use napi_derive::napi;

/// `(id, "end" | "error", detail)`: "end" with "1" when the sound played to its end. JS gets the
/// tuple as one array argument.
pub type SoundFn = ThreadsafeFunction<
    (u32, String, String),
    Unknown<'static>,
    (u32, String, String),
    napi::Status,
    false,
    true,
>;

struct Sound {
    playbin: gst::Element,
    /// audiopanorama, when the plugin is there.
    pan: Option<gst::Element>,
    /// The loops set by JS (-1: for ever), and the ones left in this play.
    loops: i32,
    loops_left: i32,
    rate: f64,
    /// It played to its end: the next play starts at 0.
    ended: bool,
}

enum Ev {
    Eos(u32),
    Error(u32, String),
}

static SOUNDS: OnceLock<Mutex<HashMap<u32, Sound>>> = OnceLock::new();
static HANDLER: Mutex<Option<SoundFn>> = Mutex::new(None);
static CTL: OnceLock<Mutex<mpsc::Sender<Ev>>> = OnceLock::new();

fn sounds() -> &'static Mutex<HashMap<u32, Sound>> {
    SOUNDS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn emit(id: u32, kind: &str, detail: String) {
    if let Some(f) = HANDLER.lock().unwrap().as_ref() {
        f.call(
            (id, kind.to_string(), detail),
            ThreadsafeFunctionCallMode::NonBlocking,
        );
    }
}

fn control() -> mpsc::Sender<Ev> {
    CTL.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Ev>();
        std::thread::Builder::new()
            .name("lintel-sound".into())
            .spawn(move || {
                for ev in rx {
                    match ev {
                        Ev::Eos(id) => on_eos(id),
                        Ev::Error(id, e) => {
                            if let Some(s) = sounds().lock().unwrap().get_mut(&id) {
                                let _ = s.playbin.set_state(gst::State::Paused);
                                s.ended = true;
                            }
                            emit(id, "error", e);
                        }
                    }
                }
            })
            .expect("sound thread");
        Mutex::new(tx)
    })
    .lock()
    .unwrap()
    .clone()
}

fn on_eos(id: u32) {
    let mut map = sounds().lock().unwrap();
    let Some(s) = map.get_mut(&id) else {
        return;
    };
    if s.loops_left != 0 {
        if s.loops_left > 0 {
            s.loops_left -= 1;
        }
        seek(s, 0.0);
        return;
    }
    let _ = s.playbin.set_state(gst::State::Paused);
    s.ended = true;
    drop(map);
    emit(id, "end", "1".into());
}

/// A flushing seek to `secs` at the sound's rate.
fn seek(s: &Sound, secs: f64) {
    let at = gst::ClockTime::from_nseconds((secs.max(0.0) * 1e9) as u64);
    let flags = gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE;
    let _ = if s.rate == 1.0 {
        s.playbin.seek_simple(flags, at)
    } else {
        s.playbin.seek(
            s.rate,
            flags,
            gst::SeekType::Set,
            at,
            gst::SeekType::None,
            gst::ClockTime::NONE,
        )
    };
}

fn with<T>(id: u32, f: impl FnOnce(&mut Sound) -> T) -> Result<T> {
    sounds()
        .lock()
        .unwrap()
        .get_mut(&id)
        .map(f)
        .ok_or_else(|| Error::from_reason(format!("no sound {id}")))
}

fn position(s: &Sound) -> f64 {
    s.playbin
        .query_position::<gst::ClockTime>()
        .map_or(0.0, |p| p.nseconds() as f64 / 1e9)
}

/// Where sound events go (`(id, kind, detail)`); null to stop.
#[napi]
pub fn sound_set_handler(handler: Option<SoundFn>) {
    *HANDLER.lock().unwrap() = handler;
}

pub struct SoundLoadTask {
    id: u32,
    uri: String,
}

impl napi::Task for SoundLoadTask {
    type Output = f64;
    type JsValue = f64;

    fn compute(&mut self) -> Result<f64> {
        let reason = |e: &dyn std::fmt::Display| Error::from_reason(e.to_string());
        crate::os::gst_init().map_err(|e| reason(&e))?;
        let playbin = gst::ElementFactory::make("playbin")
            .property("uri", &self.uri)
            .build()
            .map_err(|e| reason(&e))?;
        // Audio only: a video stream (a music video) goes nowhere.
        if let Ok(fake) = gst::ElementFactory::make("fakesink").build() {
            playbin.set_property("video-sink", &fake);
        }
        // As rtc.rs: a test sets another sink (fakesink sync=true), so no speaker plays.
        if let Ok(desc) = std::env::var("LINTEL_AUDIO_SINK") {
            if let Ok(sink) = gst::parse::bin_from_description(&desc, true) {
                playbin.set_property("audio-sink", &sink);
            }
        }
        let pan = gst::ElementFactory::make("audiopanorama").build().ok();
        if let Some(p) = &pan {
            playbin.set_property("audio-filter", p);
        }
        let bus = playbin.bus().ok_or_else(|| reason(&"no bus"))?;
        if playbin.set_state(gst::State::Paused).is_err() {
            // The bus says why (such as "Resource not found").
            let why = bus
                .pop_filtered(&[gst::MessageType::Error])
                .and_then(|m| match m.view() {
                    gst::MessageView::Error(e) => Some(e.error().to_string()),
                    _ => None,
                })
                .unwrap_or_else(|| "it could not be opened".into());
            let _ = playbin.set_state(gst::State::Null);
            return Err(Error::from_reason(format!("{}: {why}", self.uri)));
        }
        // Preroll: the file is found, decodable and its length known.
        let msg = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(10),
            &[gst::MessageType::AsyncDone, gst::MessageType::Error],
        );
        let fail = |why: String| {
            let _ = playbin.set_state(gst::State::Null);
            Err(Error::from_reason(why))
        };
        match msg.as_ref().map(|m| m.view()) {
            Some(gst::MessageView::AsyncDone(_)) => {}
            Some(gst::MessageView::Error(e)) => return fail(e.error().to_string()),
            _ => return fail(format!("{}: not loaded in 10 s", self.uri)),
        }
        let duration = playbin
            .query_duration::<gst::ClockTime>()
            .map_or(-1.0, |d| d.nseconds() as f64 / 1e9);
        let id = self.id;
        let tx = Mutex::new(control());
        bus.set_sync_handler(move |_, msg| {
            let ev = match msg.view() {
                gst::MessageView::Eos(_) => Some(Ev::Eos(id)),
                gst::MessageView::Error(e) => Some(Ev::Error(id, e.error().to_string())),
                _ => None,
            };
            if let Some(ev) = ev {
                let _ = tx.lock().unwrap().send(ev);
            }
            gst::BusSyncReply::Drop
        });
        let old = sounds().lock().unwrap().insert(
            id,
            Sound {
                playbin,
                pan,
                loops: 0,
                loops_left: 0,
                rate: 1.0,
                ended: false,
            },
        );
        if let Some(old) = old {
            let _ = old.playbin.set_state(gst::State::Null);
        }
        Ok(duration)
    }

    fn resolve(&mut self, _env: napi::Env, output: f64) -> Result<f64> {
        Ok(output)
    }
}

/// Load a sound (a URI: file, http(s), data) as `id`. A Promise of its length in seconds (-1:
/// unknown, such as a live stream).
#[napi]
pub fn sound_load(id: u32, uri: String) -> napi::bindgen_prelude::AsyncTask<SoundLoadTask> {
    napi::bindgen_prelude::AsyncTask::new(SoundLoadTask { id, uri })
}

#[napi]
pub fn sound_play(id: u32) -> Result<()> {
    with(id, |s| {
        s.loops_left = s.loops;
        if s.ended {
            s.ended = false;
            seek(s, 0.0);
        }
        let _ = s.playbin.set_state(gst::State::Playing);
    })
}

#[napi]
pub fn sound_pause(id: u32) -> Result<()> {
    with(id, |s| {
        let _ = s.playbin.set_state(gst::State::Paused);
    })
}

/// Pause and go back to the start.
#[napi]
pub fn sound_stop(id: u32) -> Result<()> {
    with(id, |s| {
        let _ = s.playbin.set_state(gst::State::Paused);
        s.ended = false;
        seek(s, 0.0);
    })
}

#[napi]
pub fn sound_seek(id: u32, seconds: f64) -> Result<()> {
    with(id, |s| {
        s.ended = false;
        seek(s, seconds)
    })
}

/// The position in seconds, and whether it plays.
#[napi]
pub fn sound_position(id: u32) -> Result<Vec<f64>> {
    with(id, |s| {
        let playing = s.playbin.current_state() == gst::State::Playing;
        vec![position(s), if playing { 1.0 } else { 0.0 }]
    })
}

/// 0..1.
#[napi]
pub fn sound_set_volume(id: u32, volume: f64) -> Result<()> {
    with(id, |s| {
        s.playbin.set_property("volume", volume.clamp(0.0, 10.0))
    })
}

/// -1 (left) .. 1 (right). Needs audiopanorama (plugins-good); without it, nothing changes.
#[napi]
pub fn sound_set_pan(id: u32, pan: f64) -> Result<()> {
    with(id, |s| {
        if let Some(p) = &s.pan {
            p.set_property("panorama", pan.clamp(-1.0, 1.0) as f32);
        }
    })
}

/// Plays after the first: -1 for ever, 0 once.
#[napi]
pub fn sound_set_loops(id: u32, loops: i32) -> Result<()> {
    with(id, |s| {
        s.loops = loops;
        s.loops_left = loops;
    })
}

#[napi]
pub fn sound_set_rate(id: u32, rate: f64) -> Result<()> {
    with(id, |s| {
        if rate > 0.0 && rate.is_finite() && rate != s.rate {
            s.rate = rate;
            let at = position(s);
            seek(s, at);
        }
    })
}

#[napi]
pub fn sound_release(id: u32) {
    if let Some(s) = sounds().lock().unwrap().remove(&id) {
        // Null waits for the streaming threads: not under the lock or on the JS thread.
        std::thread::spawn(move || {
            let _ = s.playbin.set_state(gst::State::Null);
        });
    }
}
