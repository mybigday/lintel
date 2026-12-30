//! TextInput on the render thread (§4).
//!
//! The render thread owns the text, as the native text view does in React Native: a key edits
//! the text here and shows in the next frame, whatever the app thread is doing. JS then gets
//! `onKeyPress`, `onChange` (with an event count) and `onSelectionChange`. A value that JS sends
//! back (`text` with `mostRecentEventCount`) replaces the text only when JS had seen every edit
//! (React Native's event count), so a late echo cannot undo keys typed after it, and a parent
//! that rejects or changes the text still wins (components/text-input.js sends its value again).
//!
//! The render thread also owns focus (a press on an input focuses it; a press elsewhere blurs
//! it, as on the web), the blinking caret, the selection highlight, the IME composition, the
//! positions that need the paragraph (press → index, Up/Down, Home/End), the system clipboard,
//! and scrolling the text to keep the caret in view.
//!
//! Events go to JS as `[EV_TEXT_INPUT, tag, kind, string, string]` with numbers `[a, b]`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use skia_safe::textlayout::{Paragraph, RectHeightStyle, RectWidthStyle};
use skia_safe::{Canvas, Color, Paint, Point, Rect};
use unicode_segmentation::UnicodeSegmentation;

use crate::render::EventBatch;
use crate::scene::{Edit, Kind, Preedit, Scene, Tag};
use crate::schema::EV_TEXT_INPUT;
use crate::text::byte_index;

/// Event kinds. KEY: the key name (web `KeyboardEvent.key`), before its edit. CHANGE: the text,
/// a = event count. SELECT: a = start, b = end, the text. SUBMIT and BLUR: the text.
pub const FOCUS: u32 = 1;
pub const BLUR: u32 = 2;
pub const KEY: u32 = 3;
pub const CHANGE: u32 = 4;
pub const SELECT: u32 = 5;
pub const SUBMIT: u32 = 6;

/// Modifier bits of a key. PRIMARY is the shortcut key: Cmd on macOS, Ctrl elsewhere.
pub const MOD_SHIFT: u32 = 1;
pub const MOD_CTRL: u32 = 2;
pub const MOD_ALT: u32 = 4;
pub const MOD_META: u32 = 8;
pub const MOD_PRIMARY: u32 = 16;
/// Caps Lock is on (`Msg::Keyboard` only; the GTK loop knows it, winit does not).
#[cfg_attr(
    not(all(target_os = "linux", not(feature = "winit"))),
    allow(dead_code)
)]
pub const MOD_CAPS: u32 = 32;

/// Caret blink half-period, as Chromium.
const BLINK: Duration = Duration::from_millis(530);
const DEFAULT_SELECTION: Color = Color::from_argb(0x66, 0x33, 0x90, 0xff);

pub enum Ime {
    Preedit(String, Option<usize>),
    Commit(String),
}

struct Drag {
    id: u32,
    tag: Tag,
    /// The range the press selected: one index, or the word or line of a double or triple
    /// click. A drag keeps it and extends from its far end.
    start: usize,
    end: usize,
}

/// A value and its selection, for undo and redo.
#[derive(Clone)]
struct Snapshot {
    value: String,
    anchor: usize,
    focus: usize,
}

/// What an edit did, to group typing into one undo step as a browser does.
#[derive(Clone, Copy, PartialEq)]
enum EditKind {
    Type,
    Delete,
    Other,
}

/// One input's undo and redo steps.
#[derive(Default)]
struct History {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The last edit: its kind, when, and the caret after it. The next edit of the same kind
    /// at that caret, soon after, joins its step.
    last: Option<(EditKind, Instant, usize)>,
    /// The value after the last edit here. Another value means JS replaced it: the steps no
    /// longer apply.
    after: String,
}

/// Steps kept per input.
const UNDO_STEPS: usize = 100;
/// Typing or deleting after this pause starts a new undo step.
const UNDO_GROUP: Duration = Duration::from_secs(1);

/// A press within this time and distance of the last one counts as a double or triple click.
const MULTI_CLICK: Duration = Duration::from_millis(500);
const MULTI_CLICK_SLOP: f32 = 4.0;

/// The last press in an input, for double and triple clicks.
struct Click {
    tag: Tag,
    at: Instant,
    pos: [f32; 2],
    count: u32,
}

/// Where the window's IME should be: allowed or not, and the caret in logical window units.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ImeArea {
    pub allowed: bool,
    pub rect: [f32; 4],
}

pub struct Inputs {
    focused: Option<Tag>,
    blink_from: Instant,
    caret_on: bool,
    /// The x that Up and Down keep, so a column survives short lines.
    goal_x: Option<f32>,
    drag: Option<Drag>,
    ime_sent: Option<ImeArea>,
    history: HashMap<Tag, History>,
    /// An undo or redo puts its value back: it is not a new step.
    restoring: bool,
    click: Option<Click>,
}

impl Default for Inputs {
    fn default() -> Self {
        Inputs {
            focused: None,
            blink_from: Instant::now(),
            caret_on: true,
            goal_x: None,
            drag: None,
            ime_sent: None,
            history: HashMap::new(),
            restoring: false,
            click: None,
        }
    }
}

/// What paint needs to know (paint.rs).
#[derive(Clone, Copy, Default)]
pub struct InputPaint {
    pub focused: Option<Tag>,
    pub caret_on: bool,
}

fn emit(e: &mut EventBatch, tag: Tag, kind: u32, s1: &str, s2: &str, a: f64, b: f64) {
    let (i1, i2) = (e.string(s1.to_string()), e.string(s2.to_string()));
    e.ops.extend([EV_TEXT_INPUT, tag, kind, i1, i2]);
    e.nums.extend([a, b]);
}

fn edit(scene: &Scene, tag: Tag) -> Option<&Edit> {
    scene.nodes.get(&tag)?.edit.as_deref()
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// The UTF-16 offsets where the grapheme clusters of `s` start, and its length.
fn cluster_edges(s: &str) -> Vec<usize> {
    let mut edges = Vec::new();
    let mut at = 0;
    let mut last = 0;
    for (b, _) in s.grapheme_indices(true) {
        at += utf16_len(&s[last..b]);
        last = b;
        edges.push(at);
    }
    edges.push(utf16_len(s));
    edges
}

fn prev_edge(s: &str, i: usize) -> usize {
    cluster_edges(s)
        .into_iter()
        .rev()
        .find(|&e| e < i)
        .unwrap_or(0)
}

fn next_edge(s: &str, i: usize) -> usize {
    let len = utf16_len(s);
    cluster_edges(s).into_iter().find(|&e| e > i).unwrap_or(len)
}

/// The UTF-16 range `r` of `s`.
fn slice16(s: &str, r: std::ops::Range<usize>) -> &str {
    &s[byte_index(s, r.start)..byte_index(s, r.end)]
}

/// The start of the word before `i` (`forward`: the end of the word after it), from the
/// paragraph's ICU word breaks, so CJK words follow ICU's dictionary as in a browser. Spaces and
/// punctuation between words are skipped.
fn word_edge(p: &Paragraph, s: &str, i: usize, forward: bool) -> usize {
    let len = utf16_len(s);
    let is_word =
        |r: &std::ops::Range<usize>| slice16(s, r.clone()).chars().any(char::is_alphanumeric);
    let mut j = i;
    loop {
        if forward {
            if j >= len {
                return len;
            }
            let r = p.get_word_boundary(j as u32);
            let r = r.start.max(j)..r.end.min(len).max(j + 1);
            if is_word(&r) {
                return r.end;
            }
            j = r.end;
        } else {
            if j == 0 {
                return 0;
            }
            let r = p.get_word_boundary((j - 1) as u32);
            let r = r.start.min(j - 1)..r.end.min(j);
            if is_word(&r) {
                return r.start;
            }
            j = r.start;
        }
    }
}

/// The line of paragraph index `i`. Skia gives none for the index of a newline: that is the end
/// of the line the newline ends.
fn line_of(p: &Paragraph, i: usize) -> Option<usize> {
    p.get_line_number_at_utf16_offset(i).or_else(|| {
        p.get_line_metrics()
            .iter()
            .rposition(|m| m.start_index <= i)
    })
}

/// `text` cut to `room` UTF-16 units without splitting a character.
fn cut_to(text: &str, room: usize) -> &str {
    let mut n = 0;
    for (b, c) in text.char_indices() {
        if n + c.len_utf16() > room {
            return &text[..b];
        }
        n += c.len_utf16();
    }
    text
}

/// The line around UTF-16 index `i` of `s`: from the newline before it to the newline after it.
fn line_at(s: &str, i: usize) -> (usize, usize) {
    let units: Vec<u16> = s.encode_utf16().collect();
    let i = i.min(units.len());
    let nl = b'\n' as u16;
    let start = units[..i]
        .iter()
        .rposition(|&u| u == nl)
        .map_or(0, |p| p + 1);
    let end = units[i..]
        .iter()
        .position(|&u| u == nl)
        .map_or(units.len(), |p| i + p);
    (start, end)
}

/// The TextInput in a hit path (deepest first).
fn input_in(scene: &Scene, path: &[Tag]) -> Option<Tag> {
    path.iter().copied().find(|t| {
        scene
            .nodes
            .get(t)
            .is_some_and(|n| n.kind == Kind::TextInput)
    })
}

/// Where the paragraph of `text` starts in the children space of its TextInput.
fn paragraph_origin(scene: &Scene, text: Tag) -> Point {
    let n = &scene.nodes[&text];
    let (ox, oy) = crate::text::content_origin(n.yg);
    Point::new(n.layout[0] + ox, n.layout[1] + oy)
}

fn paragraph(scene: &mut Scene, text: Tag) -> Option<&mut Paragraph> {
    scene
        .nodes
        .get_mut(&text)?
        .text_ctx
        .as_mut()?
        .paragraph
        .as_mut()
}

/// The UTF-16 index in the paragraph of text index `i`: the composition sits before it.
fn display_index(scene: &Scene, text: Tag, i: usize) -> usize {
    match &scene.preedit {
        Some(p) if p.root == text && p.at <= i => i + utf16_len(&p.text),
        _ => i,
    }
}

/// Caret at paragraph index `i`: (x, top, height) in paragraph space. The text ends with a
/// zero-width space, so every index of the value has a glyph or a line start to sit on.
fn caret_at(p: &mut Paragraph, i: usize) -> Option<(f32, f32, f32)> {
    let line = line_of(p, i)?;
    let m = p.get_line_metrics_at(line)?;
    let (start, end, left, width) = (m.start_index, m.end_index, m.left, m.width);
    let (top, height) = (
        (m.baseline - m.ascent) as f32,
        (m.ascent + m.descent) as f32,
    );
    let x = if i <= start {
        left as f32
    } else if i >= end {
        // At a hard line break: after the last glyph of the line.
        (left + width) as f32
    } else {
        match p.get_glyph_info_at_utf16_offset(i) {
            Some(g) => g.grapheme_layout_bounds.left,
            None => (left + width) as f32,
        }
    };
    Some((x, top, height))
}

impl Inputs {
    pub fn paint_state(&self) -> InputPaint {
        InputPaint {
            focused: self.focused,
            caret_on: self.caret_on,
        }
    }

    /// Show the caret now and start the blink again (after any input).
    fn wake_caret(&mut self, scene: &mut Scene) {
        self.blink_from = Instant::now();
        if !std::mem::replace(&mut self.caret_on, true) {
            scene.paint_dirty = true;
        }
    }

    /// Advance the blink. True when the caret appeared or went away (repaint, no layout).
    pub fn blink(&mut self, now: Instant) -> bool {
        if self.focused.is_none() {
            return false;
        }
        let on =
            (now.duration_since(self.blink_from).as_millis() / BLINK.as_millis()).is_multiple_of(2);
        std::mem::replace(&mut self.caret_on, on) != on
    }

    /// When the caret next blinks.
    pub fn next_blink(&self, now: Instant) -> Option<Instant> {
        self.focused?;
        let since = now.duration_since(self.blink_from).as_millis();
        let left = BLINK.as_millis() - since % BLINK.as_millis();
        Some(now + Duration::from_millis(left as u64))
    }

    pub fn focus(&mut self, scene: &mut Scene, tag: Tag, events: &mut EventBatch) {
        if self.focused == Some(tag) || edit(scene, tag).is_none() {
            return;
        }
        if let Some(old) = self.focused {
            self.blur(scene, old, events);
        }
        self.focused = Some(tag);
        self.goal_x = None;
        self.wake_caret(scene);
        scene.paint_dirty = true;
        emit(events, tag, FOCUS, "", "", 0.0, 0.0);
    }

    pub fn blur(&mut self, scene: &mut Scene, tag: Tag, events: &mut EventBatch) {
        if self.focused != Some(tag) {
            return;
        }
        self.focused = None;
        self.drag = None;
        self.clear_preedit(scene);
        if let Some(n) = scene.nodes.get_mut(&tag) {
            // A single-line input shows its start again, as in a browser.
            if !n.style.input.multiline {
                n.scroll_offset = [0.0, 0.0];
            }
        }
        scene.paint_dirty = true;
        let text = edit(scene, tag)
            .map(|e| e.value.clone())
            .unwrap_or_default();
        emit(events, tag, BLUR, &text, "", 0.0, 0.0);
    }

    pub fn remove(&mut self, scene: &mut Scene, tag: Tag) {
        self.history.remove(&tag);
        if self.focused == Some(tag) {
            self.focused = None;
            self.drag = None;
            scene.preedit = None;
        }
    }

    fn clear_preedit(&mut self, scene: &mut Scene) {
        if let Some(p) = scene.preedit.take() {
            scene.mark_text_dirty(p.root);
        }
    }

    /// Move the selection; `onSelectionChange` when it changed.
    pub fn select(
        &mut self,
        scene: &mut Scene,
        tag: Tag,
        anchor: usize,
        focus: usize,
        events: &mut EventBatch,
    ) {
        let Some(e) = scene
            .nodes
            .get_mut(&tag)
            .and_then(|n| n.edit.as_deref_mut())
        else {
            return;
        };
        let before = e.range();
        e.anchor = anchor;
        e.focus = focus;
        e.clamp();
        let (start, end) = e.range();
        if (start, end) != before {
            let text = e.value.clone();
            emit(events, tag, SELECT, &text, "", start as f64, end as f64);
        }
        self.wake_caret(scene);
        scene.paint_dirty = true;
    }

    /// Put `text` in place of the UTF-16 range `from..to`, inside maxLength. Sends `onChange`
    /// and `onSelectionChange`.
    fn replace(
        &mut self,
        scene: &mut Scene,
        tag: Tag,
        from: usize,
        to: usize,
        text: &str,
        events: &mut EventBatch,
    ) {
        let input = scene.nodes[&tag].style.input;
        let Some(e) = scene
            .nodes
            .get_mut(&tag)
            .and_then(|n| n.edit.as_deref_mut())
        else {
            return;
        };
        if !input.editable {
            return;
        }
        let room = input
            .max_length
            .map_or(usize::MAX, |max| max.saturating_sub(e.len() - (to - from)));
        let text = cut_to(text, room);
        if text.is_empty() && from == to {
            return;
        }
        if !self.restoring {
            let kind = if text.is_empty() {
                EditKind::Delete
            } else if !text.contains(char::is_whitespace) {
                EditKind::Type
            } else {
                EditKind::Other
            };
            let h = self.history.entry(tag).or_default();
            if h.after != e.value {
                *h = History::default();
            }
            let now = Instant::now();
            // Deleting backwards ends where it starts: `from` is the caret after it. Typing over a
            // selection starts a step; the typing after it joins that step.
            let joins = h.last.is_some_and(|(k, at, caret)| {
                k == kind
                    && kind != EditKind::Other
                    && (kind != EditKind::Type || from == to)
                    && now - at < UNDO_GROUP
                    && caret == if kind == EditKind::Delete { to } else { from }
            });
            if !joins {
                h.undo.push(Snapshot {
                    value: e.value.clone(),
                    anchor: e.anchor,
                    focus: e.focus,
                });
                if h.undo.len() > UNDO_STEPS {
                    h.undo.remove(0);
                }
            }
            h.redo.clear();
            h.last = Some((kind, now, from + utf16_len(text)));
        }
        let (b0, b1) = (byte_index(&e.value, from), byte_index(&e.value, to));
        e.value.replace_range(b0..b1, text);
        if let Some(h) = self.history.get_mut(&tag) {
            h.after = e.value.clone();
        }
        e.event_count += 1;
        let (value, count) = (e.value.clone(), e.event_count);
        emit(events, tag, CHANGE, &value, "", count as f64, 0.0);
        let caret = from + utf16_len(text);
        self.select(scene, tag, caret, caret, events);
        if let Some(child) = scene.input_text_child(tag) {
            scene.mark_text_dirty(child);
        }
    }

    /// Undo (or redo) the last edit step of input `tag`.
    fn undo(&mut self, scene: &mut Scene, tag: Tag, redo: bool, events: &mut EventBatch) {
        let Some(ed) = edit(scene, tag) else {
            return;
        };
        let now = Snapshot {
            value: ed.value.clone(),
            anchor: ed.anchor,
            focus: ed.focus,
        };
        let len = ed.len();
        let Some(h) = self.history.get_mut(&tag) else {
            return;
        };
        if h.after != now.value {
            *h = History::default();
            return;
        }
        let (from, to) = if redo {
            (&mut h.redo, &mut h.undo)
        } else {
            (&mut h.undo, &mut h.redo)
        };
        let Some(back) = from.pop() else {
            return;
        };
        to.push(now);
        h.last = None;
        h.after = back.value.clone();
        self.restoring = true;
        self.replace(scene, tag, 0, len, &back.value, events);
        self.restoring = false;
        self.select(scene, tag, back.anchor, back.focus, events);
    }

    fn insert(&mut self, scene: &mut Scene, tag: Tag, text: &str, events: &mut EventBatch) {
        let Some(e) = edit(scene, tag) else {
            return;
        };
        let (start, end) = e.range();
        let text = if scene.nodes[&tag].style.input.multiline {
            text.to_string()
        } else {
            text.replace("\r\n", " ").replace(['\n', '\r'], " ")
        };
        self.replace(scene, tag, start, end, &text, events);
    }

    /// The text index at a window point inside input `tag`.
    fn index_at(&self, scene: &mut Scene, tag: Tag, pos: [f32; 2]) -> Option<usize> {
        let text = scene.input_text_child(tag)?;
        let n = &scene.nodes[&text];
        let (ox, oy) = crate::text::content_origin(n.yg);
        let local = n.world.invert()?.map_point(Point::new(pos[0], pos[1]));
        let len = edit(scene, tag)?.len();
        let p = paragraph(scene, text)?;
        let i = p
            .get_glyph_position_at_coordinate((local.x - ox, local.y - oy))
            .position
            .max(0) as usize;
        Some(i.min(len))
    }

    /// A pointer event with its hit path (deepest first). The JS responder still gets it.
    pub fn pointer(
        &mut self,
        scene: &mut Scene,
        phase: u32,
        id: u32,
        pos: [f32; 2],
        path: &[Tag],
        events: &mut EventBatch,
    ) {
        use crate::platform::{PHASE_CANCEL, PHASE_DOWN, PHASE_MOVE, PHASE_UP};
        match phase {
            PHASE_DOWN => {
                let Some(tag) = input_in(scene, path) else {
                    if let Some(old) = self.focused {
                        self.blur(scene, old, events);
                    }
                    return;
                };
                self.focus(scene, tag, events);
                self.clear_preedit(scene);
                let Some(i) = self.index_at(scene, tag, pos) else {
                    return;
                };
                self.goal_x = None;
                let now = Instant::now();
                let count = match &self.click {
                    Some(c)
                        if c.tag == tag
                            && now - c.at < MULTI_CLICK
                            && (c.pos[0] - pos[0]).abs() <= MULTI_CLICK_SLOP
                            && (c.pos[1] - pos[1]).abs() <= MULTI_CLICK_SLOP =>
                    {
                        c.count % 3 + 1
                    }
                    _ => 1,
                };
                self.click = Some(Click {
                    tag,
                    at: now,
                    pos,
                    count,
                });
                // As in a browser: a double click selects the word, a triple click the line
                // (up to the newlines; the whole value of a single-line input).
                let (from, to) = match count {
                    2 => self.word_at(scene, tag, i),
                    3 => line_at(
                        &edit(scene, tag)
                            .map(|e| e.value.clone())
                            .unwrap_or_default(),
                        i,
                    ),
                    _ => (i, i),
                };
                self.drag = Some(Drag {
                    id,
                    tag,
                    start: from,
                    end: to,
                });
                self.select(scene, tag, from, to, events);
            }
            PHASE_MOVE => {
                let Some((tag, start, end)) = self
                    .drag
                    .as_ref()
                    .filter(|d| d.id == id)
                    .map(|d| (d.tag, d.start, d.end))
                else {
                    return;
                };
                if let Some(i) = self.index_at(scene, tag, pos) {
                    let (anchor, focus) = if i < start {
                        (end, i)
                    } else if i > end {
                        (start, i)
                    } else {
                        (start, end)
                    };
                    self.select(scene, tag, anchor, focus, events);
                }
            }
            PHASE_UP | PHASE_CANCEL => {
                if self.drag.as_ref().is_some_and(|d| d.id == id) {
                    self.drag = None;
                }
            }
            _ => {}
        }
    }

    /// A JS command: `setSelection(start, end)`.
    pub fn set_selection(&mut self, scene: &mut Scene, tag: Tag, args: &[f64], e: &mut EventBatch) {
        let arg = |i: usize| args.get(i).copied().unwrap_or(0.0).max(0.0) as usize;
        self.select(scene, tag, arg(0), arg(1), e);
    }

    /// A key press. Only the focused input gets keys; `onKeyPress` comes before the edit.
    pub fn key(&mut self, scene: &mut Scene, key: &str, text: &str, mods: u32, e: &mut EventBatch) {
        let Some(tag) = self.focused else {
            return;
        };
        if scene.preedit.is_some() {
            // The IME owns the keys while it composes (winit sends none then on most platforms).
            return;
        }
        self.wake_caret(scene);
        emit(e, tag, KEY, key, "", 0.0, mods as f64);
        let Some(ed) = edit(scene, tag) else {
            return;
        };
        let (value, anchor, focus) = (ed.value.clone(), ed.anchor, ed.focus);
        let (start, end) = ed.range();
        let len = utf16_len(&value);
        let input = scene.nodes[&tag].style.input;
        let shift = mods & MOD_SHIFT != 0;
        let primary = mods & MOD_PRIMARY != 0;
        // Word moves: Alt on macOS, Ctrl elsewhere.
        let word = if cfg!(target_os = "macos") {
            mods & MOD_ALT != 0
        } else {
            mods & MOD_CTRL != 0
        };
        // Move the caret, or the selection focus with Shift.
        let move_to = |s: &mut Self, scene: &mut Scene, i: usize, e: &mut EventBatch| {
            if shift {
                s.select(scene, tag, anchor, i, e)
            } else {
                s.select(scene, tag, i, i, e)
            }
        };
        if !matches!(key, "ArrowUp" | "ArrowDown") {
            self.goal_x = None;
        }
        match key {
            "Backspace" if start == end => {
                let from = if word {
                    self.word(scene, tag, &value, start, false)
                } else {
                    prev_edge(&value, start)
                };
                self.replace(scene, tag, from, start, "", e)
            }
            "Delete" if start == end => {
                let to = if word {
                    self.word(scene, tag, &value, end, true)
                } else {
                    next_edge(&value, end)
                };
                self.replace(scene, tag, start, to, "", e)
            }
            "Backspace" | "Delete" => self.replace(scene, tag, start, end, "", e),
            "ArrowLeft" if !shift && start != end => self.select(scene, tag, start, start, e),
            "ArrowRight" if !shift && start != end => self.select(scene, tag, end, end, e),
            "ArrowLeft" => {
                let i = if word {
                    self.word(scene, tag, &value, focus, false)
                } else {
                    prev_edge(&value, focus)
                };
                move_to(self, scene, i, e)
            }
            "ArrowRight" => {
                let i = if word {
                    self.word(scene, tag, &value, focus, true)
                } else {
                    next_edge(&value, focus)
                };
                move_to(self, scene, i, e)
            }
            "Home" | "ArrowUp" if primary => move_to(self, scene, 0, e),
            "End" | "ArrowDown" if primary => move_to(self, scene, len, e),
            "ArrowUp" | "ArrowDown" => {
                if let Some(i) = self.vertical(scene, tag, key == "ArrowUp") {
                    move_to(self, scene, i, e)
                }
            }
            "Home" | "End" => {
                if let Some(i) = self.line_edge(scene, tag, key == "Home") {
                    move_to(self, scene, i, e)
                }
            }
            "Enter" if input.multiline => self.insert(scene, tag, "\n", e),
            "Enter" => {
                emit(e, tag, SUBMIT, &value, "", 0.0, 0.0);
                // As react-native-web: a single line blurs unless blurOnSubmit is false.
                if input.blur_on_submit != Some(false) {
                    self.blur(scene, tag, e);
                }
            }
            _ if primary && mods & MOD_ALT == 0 => {
                let selected = (start != end && !input.secure).then(|| {
                    let (b0, b1) = (byte_index(&value, start), byte_index(&value, end));
                    value[b0..b1].to_string()
                });
                match key.to_lowercase().as_str() {
                    "a" => self.select(scene, tag, 0, len, e),
                    "z" => self.undo(scene, tag, shift, e),
                    "y" => self.undo(scene, tag, true, e),
                    "c" => {
                        if let Some(s) = selected {
                            copy(s)
                        }
                    }
                    "x" => {
                        if let Some(s) = selected.filter(|_| input.editable) {
                            copy(s);
                            self.replace(scene, tag, start, end, "", e);
                        }
                    }
                    "v" => {
                        if let Some(s) = paste() {
                            self.insert(scene, tag, &s, e)
                        }
                    }
                    _ => {}
                }
            }
            "Tab" => self.tab(scene, tag, shift, e),
            "Escape" => {}
            _ => {
                // Control characters are not text (Ctrl+A gives "\u{1}" on some platforms).
                let text: String = text.chars().filter(|c| !c.is_control()).collect();
                if !text.is_empty() {
                    self.insert(scene, tag, &text, e);
                }
            }
        }
    }

    /// The word (or the run of spaces or marks) around index `i`.
    fn word_at(&self, scene: &mut Scene, tag: Tag, i: usize) -> (usize, usize) {
        let Some(len) = edit(scene, tag).map(Edit::len) else {
            return (i, i);
        };
        let Some(p) = scene
            .input_text_child(tag)
            .and_then(|text| paragraph(scene, text))
        else {
            return (i, i);
        };
        // At the end, the word before the caret.
        let r = p.get_word_boundary(i.min(len.saturating_sub(1)) as u32);
        (r.start.min(len), r.end.min(len))
    }

    /// Tab: focus the next shown TextInput in tree order (Shift: the one before), as a browser
    /// does between its fields; it wraps around. One input alone keeps the focus.
    fn tab(&mut self, scene: &mut Scene, tag: Tag, back: bool, events: &mut EventBatch) {
        let mut inputs = Vec::new();
        let mut stack = vec![crate::scene::ROOT];
        while let Some(t) = stack.pop() {
            let Some(n) = scene.nodes.get(&t) else {
                continue;
            };
            if n.style.display_none {
                continue;
            }
            if n.kind == Kind::TextInput {
                inputs.push(t);
            }
            stack.extend(n.children.iter().rev());
        }
        let Some(at) = inputs.iter().position(|&t| t == tag) else {
            return;
        };
        let n = inputs.len();
        let next = inputs[if back { (at + n - 1) % n } else { (at + 1) % n }];
        if next == tag {
            return;
        }
        self.focus(scene, next, events);
        // As a browser: the field's text is selected when Tab enters it.
        let len = edit(scene, next).map_or(0, Edit::len);
        self.select(scene, next, 0, len, events);
    }

    /// A word move from `i` (keys never come during a composition, so paragraph indices are
    /// text indices). Without a paragraph yet: the start or the end.
    fn word(&self, scene: &mut Scene, tag: Tag, value: &str, i: usize, forward: bool) -> usize {
        let fallback = if forward { utf16_len(value) } else { 0 };
        let Some(text) = scene.input_text_child(tag) else {
            return fallback;
        };
        match paragraph(scene, text) {
            Some(p) => word_edge(p, value, i, forward),
            None => fallback,
        }
    }

    /// The index Up or Down moves the selection focus to.
    fn vertical(&mut self, scene: &mut Scene, tag: Tag, up: bool) -> Option<usize> {
        let text = scene.input_text_child(tag)?;
        let ed = edit(scene, tag)?;
        let (focus, len) = (ed.focus, ed.len());
        let at = display_index(scene, text, focus);
        let p = paragraph(scene, text)?;
        let (x, _, _) = caret_at(p, at)?;
        let goal = *self.goal_x.get_or_insert(x);
        let line = line_of(p, at)?;
        let target = if up {
            line.checked_sub(1)
        } else {
            Some(line + 1)
        };
        let Some(m) = target.and_then(|l| p.get_line_metrics_at(l)) else {
            // No line there: the start or the end, as in a browser.
            return Some(if up { 0 } else { len });
        };
        let y = (m.baseline - m.ascent / 2.0) as f32;
        let i = p
            .get_glyph_position_at_coordinate((goal, y))
            .position
            .max(0) as usize;
        Some(i.min(len))
    }

    /// The start or the end of the visual line of the selection focus.
    fn line_edge(&self, scene: &mut Scene, tag: Tag, start: bool) -> Option<usize> {
        let text = scene.input_text_child(tag)?;
        let ed = edit(scene, tag)?;
        let (focus, len) = (ed.focus, ed.len());
        let at = display_index(scene, text, focus);
        let p = paragraph(scene, text)?;
        let line = line_of(p, at)?;
        let m = p.get_line_metrics_at(line)?;
        let end = if line + 1 == p.line_number() {
            len
        } else if m.hard_break {
            // Before the newline.
            m.end_index
        } else {
            // A wrapped line: before the space it wraps at, so the caret stays on the line.
            m.end_excluding_whitespaces.max(m.start_index)
        };
        Some(if start { m.start_index } else { end }.min(len))
    }

    pub fn ime(&mut self, scene: &mut Scene, ime: Ime, events: &mut EventBatch) {
        let Some(tag) = self.focused else {
            return;
        };
        if !scene.nodes[&tag].style.input.editable {
            return;
        }
        self.wake_caret(scene);
        match ime {
            Ime::Preedit(text, cursor) => {
                let (Some(root), Some(ed)) = (scene.input_text_child(tag), edit(scene, tag)) else {
                    return;
                };
                let at = ed.range().0;
                let next = (!text.is_empty()).then(|| {
                    // winit gives the caret as a byte offset in the composition.
                    let cursor = cursor.map_or(text.len(), |c| c.min(text.len()));
                    Preedit {
                        root,
                        at,
                        cursor: text.get(..cursor).map_or(0, utf16_len),
                        text,
                    }
                });
                if scene.preedit != next {
                    scene.preedit = next;
                    scene.mark_text_dirty(root);
                }
            }
            Ime::Commit(text) => {
                self.clear_preedit(scene);
                if !text.is_empty() {
                    self.insert(scene, tag, &text, events);
                }
            }
        }
    }

    /// Scroll the focused input so its caret shows. True when the offset changed.
    pub fn follow_caret(&mut self, scene: &mut Scene) -> bool {
        let Some(tag) = self.focused else {
            return false;
        };
        let Some(caret) = caret_rect(scene, tag) else {
            return false;
        };
        let Some(text) = scene.input_text_child(tag) else {
            return false;
        };
        let t = scene.nodes[&text].layout;
        let n = &scene.nodes[&tag];
        let (pl, pt) = crate::text::content_origin(n.yg);
        let (pr, pb) = unsafe {
            use crate::yoga::{self, edge};
            (
                yoga::YGNodeLayoutGetBorder(n.yg, edge::RIGHT)
                    + yoga::YGNodeLayoutGetPadding(n.yg, edge::RIGHT),
                yoga::YGNodeLayoutGetBorder(n.yg, edge::BOTTOM)
                    + yoga::YGNodeLayoutGetPadding(n.yg, edge::BOTTOM),
            )
        };
        let [_, _, w, h] = n.layout;
        let follow = |offset: f32, lo: f32, hi: f32, view_lo: f32, view_hi: f32, extent: f32| {
            let mut o = offset;
            if hi - o > view_hi {
                o = hi - view_hi;
            }
            if lo - o < view_lo {
                o = lo - view_lo;
            }
            // The caret can stand just past the text (after its last glyph).
            o.clamp(0.0, (extent.max(hi.ceil()) - view_hi).max(0.0))
        };
        let [sx, sy] = n.scroll_offset;
        let nx = follow(sx, caret.left, caret.right, pl, w - pr, t[0] + t[2]);
        let ny = if n.style.input.multiline {
            follow(sy, caret.top, caret.bottom, pt, h - pb, t[1] + t[3])
        } else {
            0.0
        };
        let node = scene.nodes.get_mut(&tag).unwrap();
        if node.scroll_offset == [nx, ny] {
            return false;
        }
        node.scroll_offset = [nx, ny];
        scene.paint_dirty = true;
        true
    }

    /// The IME state the window should have now, when it differs from what was sent.
    pub fn ime_area(&mut self, scene: &mut Scene) -> Option<ImeArea> {
        let area = match self.focused {
            Some(tag) if scene.nodes[&tag].style.input.editable => {
                let caret = caret_rect(scene, tag);
                let n = &scene.nodes[&tag];
                let [sx, sy] = n.scroll_offset;
                let r = caret.map(|c| n.world.map_rect(c.with_offset((-sx, -sy))).0);
                ImeArea {
                    allowed: true,
                    rect: r.map_or([0.0; 4], |r| [r.left, r.top, r.width(), r.height()]),
                }
            }
            _ => ImeArea {
                allowed: false,
                rect: [0.0; 4],
            },
        };
        if self.ime_sent == Some(area) {
            return None;
        }
        self.ime_sent = Some(area);
        Some(area)
    }
}

/// The system clipboard. A failure (no clipboard service) is logged and the edit goes on.
fn copy(text: String) {
    if let Err(e) = crate::clipboard::set_text(text) {
        eprintln!("[lintel] clipboard write failed: {e}");
    }
}

fn paste() -> Option<String> {
    match crate::clipboard::get_text() {
        Ok(t) => t.filter(|t| !t.is_empty()),
        Err(e) => {
            eprintln!("[lintel] clipboard read failed: {e}");
            None
        }
    }
}

/// The caret rect of an input in its children space (before the scroll offset).
fn caret_rect(scene: &mut Scene, tag: Tag) -> Option<Rect> {
    let text = scene.input_text_child(tag)?;
    let i = match &scene.preedit {
        Some(p) if p.root == text => p.at + p.cursor,
        _ => display_index(scene, text, edit(scene, tag)?.focus),
    };
    let o = paragraph_origin(scene, text);
    let (x, top, height) = caret_at(paragraph(scene, text)?, i)?;
    Some(Rect::from_xywh(o.x + x, o.y + top, 1.0, height))
}

/// The selection highlight, under the text (in the input's scrolled children space).
pub fn paint_selection(scene: &mut Scene, tag: Tag, canvas: &Canvas, state: InputPaint) {
    if state.focused != Some(tag) || scene.preedit.is_some() {
        return;
    }
    let input = scene.nodes[&tag].style.input;
    let Some((start, end)) = edit(scene, tag).map(Edit::range) else {
        return;
    };
    if start == end {
        return;
    }
    let Some(text) = scene.input_text_child(tag) else {
        return;
    };
    let o = paragraph_origin(scene, text);
    let Some(p) = paragraph(scene, text) else {
        return;
    };
    let boxes = p.get_rects_for_range(start..end, RectHeightStyle::Max, RectWidthStyle::Tight);
    let mut paint = Paint::default();
    paint.set_color(input.selection_color.unwrap_or(DEFAULT_SELECTION));
    if input.selection_color.is_some_and(|c| c.a() == 0xff) {
        // An opaque selectionColor would hide the text: draw it as a highlight.
        paint.set_alpha(0x66);
    }
    for b in boxes {
        canvas.draw_rect(b.rect.with_offset((o.x, o.y)), &paint);
    }
}

/// The caret, over the text.
pub fn paint_caret(scene: &mut Scene, tag: Tag, canvas: &Canvas, state: InputPaint) {
    let input = scene.nodes[&tag].style.input;
    if state.focused != Some(tag) || !state.caret_on || !input.editable {
        return;
    }
    let collapsed = edit(scene, tag).is_some_and(|e| e.anchor == e.focus);
    if !collapsed && scene.preedit.is_none() {
        return;
    }
    let Some(text) = scene.input_text_child(tag) else {
        return;
    };
    let color = input
        .cursor_color
        .or_else(|| scene.nodes[&text].style.text.color);
    let Some(r) = caret_rect(scene, tag) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color.unwrap_or(Color::BLACK));
    canvas.draw_rect(r, &paint);
}
