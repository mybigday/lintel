//! Lottie nodes (lottie-react-native contract), played with Skia's Skottie.
//!
//! - JS sends the animation JSON (`animationJson`, filters already applied). A worker thread
//!   parses it, so a large file does not hold up a frame; the result comes back as
//!   `Msg::Lottie`.
//! - The render thread owns the players. `tick` advances each playing player to the predicted
//!   present time of the frame, so playback follows vblank, not a JS timer.
//! - Commands: `play [start, end]` (frames, NaN = not given), `pause`, `resume`, `reset`.
//! - Events (`EV_LOTTIE`): ops `[EV, tag, kind, strIdx]`, nums `[a]`. Kinds: 1 finish
//!   (a = 1 when cancelled), 2 loop, 3 failure (the string is the message).

use std::collections::HashMap;
use std::thread;

use crossbeam_channel::Sender;
use skia_safe::{skottie, Canvas, ClipOp, FontMgr, Rect};

use crate::lottie_changes::Changes;
use crate::render::{EventBatch, Msg};
use crate::scene::{ResizeMode, Style, Tag};

const FINISH: u32 = 1;
const LOOP: u32 = 2;
const FAILURE: u32 = 3;

/// The last drawable frame is just before the out point: layers end at `op`.
const END_EPSILON: f64 = 1e-3;

pub struct Player {
    anim: Option<skottie::Animation>,
    /// When the picture changes, so a still stretch is not repainted.
    changes: Changes,
    /// The load in flight. A parse result for an older load is dropped.
    generation: u64,
    /// Current frame, on the animation's timeline (`ip` to `op`).
    frame: f64,
    playing: bool,
    auto_play: bool,
    looping: bool,
    speed: f64,
    /// The segment of the last `play(start, end)`; the whole animation when None.
    segment: Option<(f64, f64)>,
    /// Present time of the last tick, ms. None right after a start: the next tick starts there.
    last_t: Option<f64>,
    pub resize_mode: ResizeMode,
}

impl Player {
    fn new() -> Player {
        Player {
            anim: None,
            changes: Changes::default(),
            generation: 0,
            frame: 0.0,
            playing: false,
            auto_play: false,
            looping: false,
            speed: 1.0,
            segment: None,
            last_t: None,
            resize_mode: ResizeMode::Contain,
        }
    }

    /// The playback range in frames, `[start, end)`.
    fn range(&self) -> Option<(f64, f64)> {
        let anim = self.anim.as_ref()?;
        let (ip, op) = (anim.in_point() as f64, anim.out_point() as f64);
        Some(match self.segment {
            Some((a, b)) => (a.clamp(ip, op), b.clamp(ip, op)),
            None => (ip, op),
        })
    }

    fn start_frame(&self) -> f64 {
        match self.range() {
            Some((a, b)) if self.speed < 0.0 => (b - END_EPSILON).max(a),
            Some((a, _)) => a,
            None => 0.0,
        }
    }

    fn play(&mut self) {
        self.playing = true;
        self.last_t = None;
    }

    /// Draw the current frame into `rect` (local space of the node).
    pub fn paint(&self, canvas: &Canvas, rect: Rect) {
        let Some(anim) = &self.anim else {
            return;
        };
        let size = anim.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let (sx, sy) = (rect.width() / size.width, rect.height() / size.height);
        // As lottie-react-native (center draws like contain there).
        let scale = match self.resize_mode {
            ResizeMode::Cover => sx.max(sy),
            _ => sx.min(sy),
        };
        let (w, h) = (size.width * scale, size.height * scale);
        let dst = Rect::from_xywh(
            rect.left + (rect.width() - w) / 2.0,
            rect.top + (rect.height() - h) / 2.0,
            w,
            h,
        );
        // Skottie seeks by frame index relative to the in point.
        anim.seek_frame(self.frame - anim.in_point() as f64);
        canvas.save();
        canvas.clip_rect(rect, ClipOp::Intersect, true);
        anim.render(canvas, dst);
        canvas.restore();
    }
}

pub struct Lotties {
    players: HashMap<Tag, Player>,
    tx: Sender<Msg>,
    next_generation: u64,
}

/// A parse result from the worker thread.
pub struct Loaded {
    tag: Tag,
    generation: u64,
    result: Result<(skottie::Animation, Changes), String>,
}

impl Lotties {
    pub fn new(tx: Sender<Msg>) -> Lotties {
        Lotties {
            players: HashMap::new(),
            tx,
            next_generation: 1,
        }
    }

    pub fn get(&self, tag: &Tag) -> Option<&Player> {
        self.players.get(tag)
    }

    pub fn is_running(&self) -> bool {
        self.players.values().any(|p| p.playing && p.anim.is_some())
    }

    /// Apply the node props that the player reads.
    pub fn sync(&mut self, tag: Tag, style: &Style) {
        let p = self.players.entry(tag).or_insert_with(Player::new);
        p.looping = style.looping;
        p.auto_play = style.auto_play;
        p.speed = style.speed;
        p.resize_mode = style.resize_mode;
    }

    /// A new animation JSON: parse it on a worker thread.
    pub fn load(&mut self, tag: Tag, json: String) {
        let generation = self.next_generation;
        self.next_generation += 1;
        let p = self.players.entry(tag).or_insert_with(Player::new);
        p.generation = generation;
        let tx = self.tx.clone();
        let spawned = thread::Builder::new()
            .name("lottie-parse".into())
            .spawn(move || {
                crate::os::set_thread_priority(crate::os::Priority::Background);
                // The system font manager (a shared Skia singleton; FontMgr is not Send).
                let font_mgr = FontMgr::new();
                // Text layers use the system fonts; embedded `data:` images and fonts load
                // through the local provider. Remote assets are not fetched (the JS
                // side inlines what the animation needs).
                let result = skottie::Builder::new()
                    .set_font_manager(font_mgr.clone())
                    .set_resource_provider(font_mgr)
                    .make(&json)
                    .map(|anim| (anim, Changes::from_json(&json)))
                    .ok_or_else(|| "Lottie: the animation JSON could not be parsed".to_string());
                let _ = tx.send(Msg::Lottie(Loaded {
                    tag,
                    generation,
                    result,
                }));
            });
        if let Err(e) = spawned {
            eprintln!("[lintel] lottie: cannot start the parse thread: {e}");
        }
    }

    /// A parse result. Returns true when the picture changed.
    pub fn loaded(&mut self, l: Loaded, events: &mut EventBatch) -> bool {
        let Some(p) = self.players.get_mut(&l.tag) else {
            return false;
        };
        if p.generation != l.generation {
            return false; // a newer source replaced it
        }
        match l.result {
            Ok((anim, changes)) => {
                p.anim = Some(anim);
                p.changes = changes;
                p.segment = None;
                p.frame = p.start_frame();
                p.playing = false;
                if p.auto_play {
                    p.play();
                }
                true
            }
            Err(message) => {
                p.anim = None;
                p.playing = false;
                event(events, l.tag, FAILURE, 0.0, Some(message));
                true
            }
        }
    }

    pub fn remove(&mut self, tag: Tag) {
        self.players.remove(&tag);
    }

    /// Returns false when the tag is not a Lottie node, so the caller can try other players.
    pub fn command(&mut self, tag: Tag, name: &str, args: &[f64], events: &mut EventBatch) -> bool {
        let Some(p) = self.players.get_mut(&tag) else {
            return false;
        };
        match name {
            "play" => {
                let start = args.first().copied().filter(|v| v.is_finite());
                let end = args.get(1).copied().filter(|v| v.is_finite());
                match (start, end) {
                    (Some(a), Some(b)) => {
                        // lottie-react-native: play(start, end) with end < start plays backwards.
                        p.segment = Some((a.min(b), a.max(b)));
                        if b < a {
                            p.speed = -p.speed.abs();
                        }
                        p.frame = a;
                    }
                    (Some(a), None) => {
                        p.segment = None;
                        p.frame = a;
                    }
                    _ => {
                        // From the current frame; from the start again when it had finished.
                        if let Some((a, b)) = p.range() {
                            let at_end = if p.speed < 0.0 {
                                p.frame <= a
                            } else {
                                p.frame >= b - END_EPSILON
                            };
                            if at_end {
                                p.frame = p.start_frame();
                            }
                        }
                    }
                }
                p.play();
            }
            "pause" => p.playing = false,
            "resume" => {
                if p.anim.is_some() {
                    p.play();
                }
            }
            "reset" => {
                if p.playing {
                    event(events, tag, FINISH, 1.0, None);
                }
                p.playing = false;
                p.segment = None;
                p.frame = p.start_frame();
            }
            _ => {}
        }
        true
    }

    /// Advance the playing players to `t_ms` (the predicted present time). Gives the nodes whose
    /// picture changed.
    pub fn tick(&mut self, t_ms: f64, events: &mut EventBatch) -> Vec<Tag> {
        let mut changed_tags = Vec::new();
        for (&tag, p) in self.players.iter_mut() {
            if !p.playing {
                continue;
            }
            let (Some(anim), Some((a, b))) = (&p.anim, p.range()) else {
                continue;
            };
            let fps = anim.fps() as f64;
            let dt = p.last_t.map_or(0.0, |last| (t_ms - last).max(0.0));
            p.last_t = Some(t_ms);
            let from = p.frame;
            p.frame += dt / 1000.0 * fps * p.speed;
            let len = b - a;
            if len <= 0.0 {
                p.playing = false;
                changed_tags.push(tag);
                event(events, tag, FINISH, 0.0, None);
                continue;
            }
            let past_end = if p.speed < 0.0 {
                p.frame < a
            } else {
                p.frame >= b
            };
            if !past_end {
                if p.changes.between(from, p.frame) {
                    changed_tags.push(tag);
                }
                continue;
            }
            // Wrapping or stopping: repaint, without working out whether it looks the same.
            changed_tags.push(tag);
            if p.looping {
                p.frame = a + (p.frame - a).rem_euclid(len);
                event(events, tag, LOOP, 0.0, None);
            } else {
                // Rest on the last frame of the range.
                p.frame = if p.speed < 0.0 {
                    a
                } else {
                    (b - END_EPSILON).max(a)
                };
                p.playing = false;
                event(events, tag, FINISH, 0.0, None);
            }
        }
        changed_tags
    }
}

fn event(events: &mut EventBatch, tag: Tag, kind: u32, a: f64, message: Option<String>) {
    events.lottie(tag, kind, a, &message.unwrap_or_default());
}
