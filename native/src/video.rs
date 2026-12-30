//! Video (§4). The render thread owns one `Videos`; it does not know which backend runs.
//!
//! - With the `video` feature: GStreamer (`video_gst.rs`).
//! - Without it: this stub. Video nodes draw a placeholder and commands do nothing.
//!
//! Interface used by the renderer:
//! - `attach_gpu(display)` when the GPU context is current, then `set_ready()` (also offscreen)
//! - `sync(tag, style)` after a commit changed a video prop
//! - `command(tag, name, args)` for ref methods (play, pause, stop, resume, seek)
//! - `remove(tag)` when the node is deleted
//! - `message(msg, events)` for messages from GStreamer threads; true = a new frame is waiting
//! - `update(gr, events)` before paint: import the newest frames; true = a frame changed
//! - `images()` for paint, `frame_done()` after the frame is submitted

// Without the `video` feature nothing sends video messages or events.
#![cfg_attr(not(feature = "video"), allow(dead_code))]

#[cfg(feature = "video")]
pub use crate::video_gst::{VideoMsg, Videos};

/// Event kinds of `EV_VIDEO` (ops `[EV, tag, kind, strIdx]`, nums `[a, b, c]`).
pub const VIDEO_LOAD: u32 = 1; // [duration s, width, height]
pub const VIDEO_PROGRESS: u32 = 2; // [currentTime s, duration s, 0]
pub const VIDEO_END: u32 = 3;
pub const VIDEO_ERROR: u32 = 4; // string: message
pub const VIDEO_BUFFER: u32 = 5; // [isBuffering 0/1]
pub const VIDEO_READY: u32 = 6; // first frame shown

#[cfg(not(feature = "video"))]
mod stub {
    use std::collections::HashMap;
    use std::time::Duration;

    use crossbeam_channel::Sender;
    use skia_safe::{gpu, Image};

    use crate::render::{EventBatch, Msg};
    use crate::scene::{Style, Tag};

    pub struct VideoMsg(());

    pub struct Videos {
        images: HashMap<Tag, Image>,
    }

    impl Videos {
        pub fn new(_tx: Sender<Msg>) -> Self {
            Videos {
                images: HashMap::new(),
            }
        }
        pub fn attach_gpu(&mut self, _display: &glutin::display::Display) {}
        pub fn set_ready(&mut self) -> Vec<Tag> {
            Vec::new()
        }
        pub fn set_interval(&mut self, _interval: Duration) {}
        pub fn sync(&mut self, _tag: Tag, _style: &Style) {}
        pub fn command(&mut self, _tag: Tag, _name: &str, _args: &[f64]) {}
        pub fn remove(&mut self, _tag: Tag) {}
        pub fn message(&mut self, _msg: VideoMsg, _events: &mut EventBatch) -> bool {
            false
        }
        pub fn update(
            &mut self,
            _gr: Option<&mut gpu::DirectContext>,
            _events: &mut EventBatch,
        ) -> bool {
            false
        }
        pub fn images(&self) -> &HashMap<Tag, Image> {
            &self.images
        }
        pub fn frame_done(&mut self) {}
    }
}

#[cfg(not(feature = "video"))]
pub use stub::{VideoMsg, Videos};
