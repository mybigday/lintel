//! Camera (§4, §11.6): a Video node whose source is `camera://<device id>`.
//!
//! - Devices come from GStreamer's `DeviceMonitor` (`Video/Source`): v4l2 or PipeWire on Linux,
//!   Media Foundation on Windows, AVFoundation on macOS. The device id is its display name.
//! - Chromium's fake-device switches, so test setups made for Electron work here too:
//!   `--use-fake-device-for-media-stream` gives one fake camera (a moving test pattern with the
//!   time) in place of the real ones; `--use-file-for-fake-video-capture=<file>` makes it play
//!   a file in a loop (any file GStreamer decodes: y4m, mjpeg, mp4..., or one image).
//! - The preview runs on the video pipeline of video_gst.rs (`<device> ! convert ! appsink`), on
//!   the copy path: frames are RGBA in system memory, so a photo and a barcode scan read the
//!   newest frame (`last-sample`) on any thread, not on the render thread.
//! - A photo is a JPEG (Skia) in the temp directory. A scan reads codes with rxing (ZXing) from a
//!   gray copy of the frame, at most `SCAN_MAX` pixels wide; the points are in frame pixels.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use gst::prelude::*;
use skia_safe::{images, AlphaType, ColorType, Data, EncodedImageFormat, ImageInfo};

use crate::scene::Tag;

pub const URI_PREFIX: &str = "camera://";
const SCAN_MAX: u32 = 1280;
/// The id and name of the fake camera (Chromium's name for its first fake device).
const FAKE_ID: &str = "fake_device_0";
const IMAGE_EXTENSIONS: [&str; 7] = ["png", "jpg", "jpeg", "bmp", "gif", "webp", "tif"];

/// Chromium's fake-device switches, read once from the process arguments.
enum Fake {
    Pattern,
    File(std::path::PathBuf),
}

fn fake() -> Option<&'static Fake> {
    static FAKE: OnceLock<Option<Fake>> = OnceLock::new();
    FAKE.get_or_init(|| fake_from(std::env::args())).as_ref()
}

fn fake_from(args: impl Iterator<Item = String>) -> Option<Fake> {
    let mut device = false;
    let mut file = None;
    for a in args {
        if let Some(path) = a.strip_prefix("--use-file-for-fake-video-capture=") {
            file = Some(std::path::PathBuf::from(path));
        } else if a == "--use-fake-device-for-media-stream"
            || a.starts_with("--use-fake-device-for-media-stream=")
        {
            device = true;
        }
    }
    match file {
        Some(f) => Some(Fake::File(f)),
        None if device => Some(Fake::Pattern),
        None => None,
    }
}

/// Chromium's fake-device switch is on: WebRTC capture takes a fake microphone too.
#[cfg_attr(not(feature = "webrtc"), allow(dead_code))]
pub fn fake_media() -> bool {
    fake().is_some()
}

/// A fake camera that plays a video file ends: the video pipeline starts it again.
pub fn loops(uri: &str) -> bool {
    uri.starts_with(URI_PREFIX) && matches!(fake(), Some(Fake::File(_)))
}

/// Frame rate of the fake camera, and of an MJPEG file (it has no timestamps of its own).
const FAKE_FPS: u64 = 30;

fn fake_source(fake: &Fake) -> Result<gst::Element, String> {
    // Every description ends in an element named `out`; only its src pad is ghosted (ghosting
    // all unlinked pads would take the pad a decodebin links to later).
    let (desc, mjpeg) = match fake {
        Fake::Pattern => {
            // The time, so a frozen preview shows. The format is fixed as a camera's is: the
            // decodebin after this takes any format, so timeoverlay would pick its first one.
            let time = if gst::ElementFactory::find("timeoverlay").is_some() {
                "timeoverlay halignment=left valignment=top ! videoconvert ! "
            } else {
                ""
            };
            (
                format!(
                    "videotestsrc is-live=true pattern=ball \
                     ! video/x-raw,width=640,height=480,framerate={FAKE_FPS}/1 ! {time}\
                     video/x-raw,format=I420 ! queue name=out"
                ),
                false,
            )
        }
        Fake::File(path) => {
            if !path.is_file() {
                return Err(format!("no file '{}'", path.display()));
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if IMAGE_EXTENSIONS.contains(&ext.as_str()) {
                // One image: shown as a live camera.
                (
                    format!(
                        "filesrc name=file ! decodebin ! videoconvert ! imagefreeze is-live=true \
                         ! video/x-raw,framerate={FAKE_FPS}/1 ! queue name=out"
                    ),
                    false,
                )
            } else if ext == "mjpeg" || ext == "mjpg" {
                // Concatenated JPEGs, as Chromium takes them: timed below.
                (
                    "filesrc name=file ! jpegparse ! queue name=out".to_string(),
                    true,
                )
            } else {
                // A video: the camera pipeline's decodebin decodes it; it loops at its end.
                ("filesrc name=file ! queue name=out".to_string(), false)
            }
        }
    };
    let bin = gst::parse::bin_from_description(&desc, false).map_err(|e| e.to_string())?;
    if let (Fake::File(path), Some(src)) = (fake, bin.by_name("file")) {
        src.set_property("location", path.to_string_lossy().as_ref());
    }
    let out = bin
        .by_name("out")
        .and_then(|e| e.static_pad("src"))
        .ok_or("no fake source output")?;
    if mjpeg {
        time_frames(&out);
    }
    let ghost = gst::GhostPad::with_target(&out).map_err(|e| e.to_string())?;
    bin.add_pad(&ghost).map_err(|e| e.to_string())?;
    Ok(bin.upcast())
}

/// Give untimed frames (an MJPEG file) the timestamps of `FAKE_FPS`, from 0 after each seek.
fn time_frames(pad: &gst::Pad) {
    use std::sync::atomic::{AtomicU64, Ordering};
    let frame = std::sync::Arc::new(AtomicU64::new(0));
    pad.add_probe(
        gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_FLUSH,
        move |_, info| {
            match &mut info.data {
                Some(gst::PadProbeData::Buffer(buffer)) => {
                    let n = frame.fetch_add(1, Ordering::Relaxed);
                    let b = buffer.make_mut();
                    let d = gst::ClockTime::SECOND / FAKE_FPS;
                    b.set_pts(d * n);
                    b.set_dts(gst::ClockTime::NONE);
                    b.set_duration(d);
                }
                Some(gst::PadProbeData::Event(e)) if e.type_() == gst::EventType::FlushStop => {
                    frame.store(0, Ordering::Relaxed);
                }
                _ => {}
            }
            gst::PadProbeReturn::Ok
        },
    );
}

pub struct Device {
    pub id: String,
    pub name: String,
}

pub struct Photo {
    pub width: u32,
    pub height: u32,
    pub path: String,
    /// `file://` URI of `path` (Windows drive letters included).
    pub uri: String,
    pub base64: Option<String>,
}

pub struct Code {
    /// zbar's type names (QRCODE, EAN13, CODE128...), as the web camera reports them.
    pub kind: String,
    pub data: String,
    /// The bytes of `data`, in hex.
    pub raw_hex: String,
    /// Bounds in frame pixels: x, y, width, height.
    pub bounds: [f64; 4],
}

/// The appsink of each camera node, for photos and scans.
fn sinks() -> &'static Mutex<HashMap<Tag, gst_app::AppSink>> {
    static SINKS: OnceLock<Mutex<HashMap<Tag, gst_app::AppSink>>> = OnceLock::new();
    SINKS.get_or_init(Mutex::default)
}

pub fn register(tag: Tag, sink: &gst_app::AppSink) {
    sinks().lock().unwrap().insert(tag, sink.clone());
}

/// Remove the sink of `tag` if it is still this one (a new pipeline may have replaced it).
pub fn unregister(tag: Tag, sink: &gst_app::AppSink) {
    let mut map = sinks().lock().unwrap();
    if map.get(&tag) == Some(sink) {
        map.remove(&tag);
    }
}

fn monitor_devices() -> Vec<gst::Device> {
    if crate::os::gst_init().is_err() {
        return Vec::new();
    }
    let monitor = gst::DeviceMonitor::new();
    monitor.add_filter(Some("Video/Source"), None);
    if monitor.start().is_err() {
        return Vec::new();
    }
    let devices = monitor.devices().into_iter().collect();
    monitor.stop();
    devices
}

pub fn devices() -> Vec<Device> {
    // With a fake camera the real ones are not listed (and not probed), as in Chromium.
    if fake().is_some() {
        return vec![Device {
            id: FAKE_ID.into(),
            name: FAKE_ID.into(),
        }];
    }
    let mut out: Vec<Device> = Vec::new();
    for d in monitor_devices() {
        let name = d.display_name().to_string();
        if !out.iter().any(|o| o.id == name) {
            out.push(Device {
                id: name.clone(),
                name,
            });
        }
    }
    out
}

/// The source element of a device: `id` from `camera://<id>` (percent-encoded). An empty id or
/// `default` takes the first device.
pub fn source(id: &str) -> Result<gst::Element, String> {
    let id = gst::glib::uri_unescape_string(id, None::<&str>)
        .map(|s| s.to_string())
        .unwrap_or_else(|| id.to_string());
    if let Some(f) = fake() {
        return fake_source(f);
    }
    let devices = monitor_devices();
    let device = if id.is_empty() || id == "default" {
        devices.first()
    } else {
        devices.iter().find(|d| d.display_name() == id.as_str())
    };
    device
        .ok_or_else(|| format!("no camera '{id}'"))?
        .create_element(None)
        .map_err(|e| e.to_string())
}

/// The newest frame of a camera node, as tight RGBA rows.
fn newest_rgba(tag: Tag) -> Result<(u32, u32, Vec<u8>), String> {
    let sink = sinks()
        .lock()
        .unwrap()
        .get(&tag)
        .cloned()
        .ok_or("the camera is not running")?;
    let sample = sink
        .property::<Option<gst::Sample>>("last-sample")
        .ok_or("the camera has no frame yet")?;
    let info = sample
        .caps()
        .and_then(|c| gst_video::VideoInfo::from_caps(c).ok())
        .ok_or("no frame format")?;
    let buffer = sample.buffer().ok_or("no frame")?;
    let (offset, stride) = match buffer.meta::<gst_video::VideoMeta>() {
        Some(m) => (m.offset()[0], m.stride()[0] as usize),
        None => (info.offset()[0], info.stride()[0] as usize),
    };
    let map = buffer.map_readable().map_err(|e| e.to_string())?;
    let (w, h) = (info.width(), info.height());
    let row = w as usize * 4;
    let mut out = Vec::with_capacity(row * h as usize);
    for y in 0..h as usize {
        let start = offset + y * stride;
        out.extend_from_slice(map.get(start..start + row).ok_or("short frame")?);
    }
    Ok((w, h, out))
}

/// Take a photo: the newest frame as a JPEG (`quality` 0 to 1) in the temp directory.
pub fn photo(tag: Tag, quality: f64, base64: bool) -> Result<Photo, String> {
    let (w, h, rgba) = newest_rgba(tag)?;
    let info = ImageInfo::new(
        (w as i32, h as i32),
        ColorType::RGBA8888,
        AlphaType::Unpremul,
        None,
    );
    let image = images::raster_from_data(&info, Data::new_copy(&rgba), w as usize * 4)
        .ok_or("bad frame")?;
    let q = (quality.clamp(0.0, 1.0) * 100.0).round() as u32;
    let jpeg = image
        .encode(None, EncodedImageFormat::JPEG, q)
        .ok_or("JPEG encoding failed")?;
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let path = std::env::temp_dir().join(format!("lintel-camera-{millis}-{tag}.jpg"));
    std::fs::write(&path, jpeg.as_bytes()).map_err(|e| e.to_string())?;
    let uri = gst::glib::filename_to_uri(&path, None)
        .map(|u| u.to_string())
        .map_err(|e| e.to_string())?;
    Ok(Photo {
        width: w,
        height: h,
        path: path.to_string_lossy().into_owned(),
        uri,
        base64: base64.then(|| gst::glib::base64_encode(jpeg.as_bytes()).to_string()),
    })
}

/// zbar's name for a format, so a read has the type that the web camera gives.
fn type_name(f: &rxing::BarcodeFormat) -> String {
    use rxing::BarcodeFormat as F;
    match f {
        F::QR_CODE => "QRCODE",
        F::EAN_13 => "EAN13",
        F::EAN_8 => "EAN8",
        F::UPC_A => "UPCA",
        F::UPC_E => "UPCE",
        F::CODE_128 => "CODE128",
        F::CODE_39 => "CODE39",
        F::CODE_93 => "CODE93",
        F::ITF => "I25",
        F::CODABAR => "CODABAR",
        F::PDF_417 => "PDF417",
        F::RSS_14 => "DATABAR",
        F::RSS_EXPANDED => "DATABAR_EXP",
        F::DATA_MATRIX => "DATAMATRIX",
        F::AZTEC => "AZTEC",
        other => return other.to_string().to_uppercase().replace(' ', "_"),
    }
    .to_string()
}

/// Read the codes in the newest frame.
pub fn scan(tag: Tag) -> Result<Vec<Code>, String> {
    let (w, h, rgba) = newest_rgba(tag)?;
    // Gray, scaled down by a whole step so a 4K frame does not take seconds.
    let step = w.div_ceil(SCAN_MAX).max(1);
    let (sw, sh) = (w / step, h / step);
    let mut luma = Vec::with_capacity((sw * sh) as usize);
    for y in 0..sh {
        let row = ((y * step) * w) as usize * 4;
        for x in 0..sw {
            let p = row + (x * step) as usize * 4;
            let (r, g, b) = (rgba[p] as u32, rgba[p + 1] as u32, rgba[p + 2] as u32);
            luma.push(((r * 77 + g * 150 + b * 29) >> 8) as u8);
        }
    }
    let results = match rxing::helpers::detect_multiple_in_luma(luma, sw, sh) {
        Ok(r) => r,
        Err(rxing::Exceptions::NotFoundException(_)) => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let s = step as f64;
    Ok(results
        .iter()
        .map(|r| {
            let points = r.getPoints();
            let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
            for p in points {
                x0 = x0.min(p.x as f64);
                y0 = y0.min(p.y as f64);
                x1 = x1.max(p.x as f64);
                y1 = y1.max(p.y as f64);
            }
            let bounds = if points.is_empty() {
                [0.0; 4]
            } else {
                [x0 * s, y0 * s, (x1 - x0) * s, (y1 - y0) * s]
            };
            let data = r.getText().to_string();
            Code {
                kind: type_name(r.getBarcodeFormat()),
                raw_hex: data.bytes().map(|b| format!("{b:02x}")).collect(),
                data,
                bounds,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Option<Fake> {
        fake_from(args.iter().map(|a| a.to_string()))
    }

    #[test]
    fn chromium_fake_switches() {
        assert!(parse(&["node", "boot.mjs"]).is_none());
        assert!(matches!(
            parse(&["--use-fake-device-for-media-stream"]),
            Some(Fake::Pattern)
        ));
        assert!(matches!(
            parse(&["--use-fake-device-for-media-stream=fps=15"]),
            Some(Fake::Pattern)
        ));
        assert!(matches!(
            parse(&["--use-fake-device-for-media-stream", "--use-file-for-fake-video-capture=/a b.y4m"]),
            Some(Fake::File(p)) if p == std::path::Path::new("/a b.y4m")
        ));
        assert!(parse(&["--use-fake-ui-for-media-stream"]).is_none());
    }
}
