//! Image fetch and decode pool. Decoded raster images go back to the render thread,
//! which uploads them to textures and keeps an LRU cache keyed by (uri, size).

use std::io::Read;
use std::sync::Arc;
use std::thread;

use crossbeam_channel::{unbounded, Receiver, Sender};
use skia_safe::{
    image::CachingHint, images, Data, FilterMode, Image, ImageInfo, MipmapMode, Paint, Rect,
    SamplingOptions,
};

use crate::scene::Tag;

pub struct Request {
    pub tag: Tag,
    pub uri: String,
    /// Largest useful size in device pixels (the window size). We decode, then scale down to it.
    pub max_size: (i32, i32),
}

pub struct Loaded {
    pub tag: Tag,
    pub uri: String,
    pub result: Result<Image, String>,
}

pub struct ImageLoader {
    tx: Sender<Request>,
}

impl ImageLoader {
    pub fn new(threads: usize, done: impl Fn(Loaded) + Send + Sync + 'static) -> ImageLoader {
        let (tx, rx) = unbounded::<Request>();
        let done = Arc::new(done);
        for i in 0..threads {
            let rx: Receiver<Request> = rx.clone();
            let done = done.clone();
            thread::Builder::new()
                .name(format!("lintel-image-{i}"))
                .spawn(move || {
                    crate::os::set_thread_priority(crate::os::Priority::Background);
                    while let Ok(req) = rx.recv() {
                        let result = load(&req.uri).and_then(|bytes| decode(bytes, req.max_size));
                        done(Loaded {
                            tag: req.tag,
                            uri: req.uri,
                            result,
                        });
                    }
                })
                .unwrap();
        }
        ImageLoader { tx }
    }

    pub fn request(&self, req: Request) {
        let _ = self.tx.send(req);
    }
}

/// HTTP through the OS TLS stack (OpenSSL, SChannel, Security.framework) and the OS trust
/// store, as a browser would on that platform.
fn http_agent() -> &'static ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::NativeTls)
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .into()
    })
}

pub(crate) fn load(uri: &str) -> Result<Vec<u8>, String> {
    if let Some(rest) = uri.strip_prefix("data:") {
        let (meta, payload) = rest.split_once(',').ok_or("bad data uri")?;
        return if meta.ends_with(";base64") {
            base64_decode(payload)
        } else {
            Ok(payload.as_bytes().to_vec())
        };
    }
    if uri.starts_with("http://") || uri.starts_with("https://") {
        let mut body = http_agent()
            .get(uri)
            .call()
            .map_err(|e| e.to_string())?
            .into_body();
        let mut buf = Vec::new();
        body.as_reader()
            .read_to_end(&mut buf)
            .map_err(|e| e.to_string())?;
        return Ok(buf);
    }
    let path = crate::pack::uri_path(uri);
    std::fs::read(&*path).map_err(|e| format!("{path}: {e}"))
}

fn decode(bytes: Vec<u8>, max: (i32, i32)) -> Result<Image, String> {
    let lazy = images::deferred_from_encoded_data(Data::new_copy(&bytes), None)
        .ok_or("unsupported image")?;
    let (w, h) = (lazy.width(), lazy.height());
    let s = (max.0 as f32 / w as f32).min(max.1 as f32 / h as f32);
    if s >= 1.0 || max.0 <= 0 {
        return lazy
            .make_raster_image(None, CachingHint::Allow)
            .ok_or_else(|| "decode failed".into());
    }
    // Scale down on this thread, so the render thread uploads only what it can show.
    let size = (
        (w as f32 * s).round().max(1.0) as i32,
        (h as f32 * s).round().max(1.0) as i32,
    );
    let mut surface =
        skia_safe::surfaces::raster(&ImageInfo::new_n32_premul(size, None), None, None)
            .ok_or("surface")?;
    let sampling = SamplingOptions::new(FilterMode::Linear, MipmapMode::Linear);
    surface.canvas().draw_image_rect_with_sampling_options(
        &lazy,
        None,
        Rect::from_wh(size.0 as f32, size.1 as f32),
        sampling,
        &Paint::default(),
    );
    Ok(surface.image_snapshot())
}

fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut map = [255u8; 256];
    for (i, c) in T.iter().enumerate() {
        map[*c as usize] = i as u8;
    }
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        let v = map[c as usize];
        if v == 255 {
            return Err("bad base64".into());
        }
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

/// Texture LRU keyed by uri (one size per uri: the window-bounded decode).
pub struct TextureCache {
    entries: Vec<(String, Image)>,
    cap: usize,
}

impl TextureCache {
    pub fn new(cap: usize) -> TextureCache {
        TextureCache {
            entries: Vec::new(),
            cap,
        }
    }
    pub fn get(&mut self, uri: &str) -> Option<Image> {
        let i = self.entries.iter().position(|(u, _)| u == uri)?;
        let e = self.entries.remove(i);
        let img = e.1.clone();
        self.entries.push(e);
        Some(img)
    }
    pub fn put(&mut self, uri: String, img: Image) {
        self.entries.retain(|(u, _)| *u != uri);
        self.entries.push((uri, img));
        if self.entries.len() > self.cap {
            self.entries.remove(0);
        }
    }
}
