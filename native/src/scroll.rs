//! ScrollView: the scroll offset lives on the render thread (§4).
//!
//! A wheel, a drag, a `scrollTo` animation and the momentum after a drag move the offset here,
//! without a JS round trip. Paint draws the children moved by the offset (`Node::scroll_offset`),
//! so hit test and `measure` see them where they are drawn. JS gets the RN events:
//!
//! - ops `[EV_SCROLL, tag, kind]`, nums `[x, y, contentWidth, contentHeight, width, height]`.
//! - kind 1 `onScroll` (at most one per frame and node), 2 `onScrollBeginDrag`,
//!   3 `onScrollEndDrag`, 4 `onMomentumScrollBegin`, 5 `onMomentumScrollEnd`.
//!
//! Semantics, as on iOS (apps rely on them, e.g. to stop an animated scroll):
//! - `scrollTo` clamps to the laid-out content. To the offset where the list is, it does nothing.
//!   Without animation it moves at once and ends a running animation or momentum. With animation
//!   it sends `onScroll` on each frame, then `onMomentumScrollEnd`.
//! - A drag takes the gesture from JS once it moves more than `SLOP` along the scroll axis: the
//!   JS responder gets a cancel. A press without that movement stays a press.
//! - A wheel moves the offset at once. `onMomentumScrollEnd` comes when the wheel is quiet.

use std::collections::{HashMap, HashSet};

use crate::scene::{Kind, Scene, Tag};
use crate::schema::EV_SCROLL;

const SCROLL: u32 = 1;
const BEGIN_DRAG: u32 = 2;
const END_DRAG: u32 = 3;
const MOMENTUM_BEGIN: u32 = 4;
const MOMENTUM_END: u32 = 5;

/// Movement (logical px) along the scroll axis that turns a press into a drag.
const SLOP: f32 = 8.0;
/// Duration of an animated `scrollTo`, as UIScrollView.
const ANIMATION_MS: f64 = 300.0;
/// Momentum: the velocity is multiplied by this each ms (UIScrollView normal deceleration).
const DECELERATION: f64 = 0.998;
/// Momentum ends below this speed (px/ms), and does not start below it.
const MIN_VELOCITY: f64 = 0.05;
/// Pointer samples older than this (ms) do not count for the release velocity.
const VELOCITY_WINDOW_MS: f64 = 100.0;
/// A wheel line (a mouse notch) in logical px.
pub const WHEEL_LINE: f32 = 48.0;
/// A wheel scroll ends this long (ms) after the last wheel event.
const WHEEL_QUIET_MS: f64 = 150.0;

enum Motion {
    Animate {
        from: [f32; 2],
        to: [f32; 2],
        start_ms: f64,
    },
    Momentum {
        velocity: [f64; 2],
        last_ms: f64,
    },
    Wheel {
        until_ms: f64,
    },
}

struct Drag {
    /// Scroll views under the press, deepest first.
    candidates: Vec<Tag>,
    start: [f32; 2],
    /// The scroll view that took the gesture, with its offset and the pointer position then.
    claimed: Option<(Tag, [f32; 2], [f32; 2])>,
    samples: Vec<(f64, [f32; 2])>,
}

/// A pointer event: phase (1 down, 2 move, 3 up, 4 cancel), pointer id, position in logical
/// px, and host time.
pub struct PointerInput {
    pub phase: u32,
    pub id: u32,
    pub pos: [f32; 2],
    pub now_ms: f64,
}

/// What the render thread does with a pointer event after the scroll views saw it.
#[derive(PartialEq, Eq, Debug)]
pub enum PointerUse {
    /// Send it to JS.
    Forward,
    /// A scroll view took the gesture now: send JS a cancel instead.
    Claimed,
    /// A scroll view has the gesture: JS does not get it.
    Consumed,
}

#[derive(Default)]
pub struct Scrolls {
    motions: HashMap<Tag, Motion>,
    drags: HashMap<u32, Drag>,
    /// Scroll views whose offset changed since the last `onScroll`.
    dirty: HashSet<Tag>,
    /// `scrollTo` commands that wait for the layout of the transactions before them.
    deferred: Vec<(Tag, [f32; 2], bool)>,
    /// An offset changed since the render thread last asked (cached layers are stale).
    pub moved: bool,
}

/// Size of the content: the extent of the children (layout boxes, in the scroll view's space).
fn content_size(scene: &Scene, tag: Tag) -> [f32; 2] {
    let node = &scene.nodes[&tag];
    let mut size = [0.0f32; 2];
    for c in &node.children {
        if let Some(cn) = scene.nodes.get(c) {
            let [x, y, w, h] = cn.layout;
            size = [size[0].max(x + w), size[1].max(y + h)];
        }
    }
    size
}

fn max_offset(scene: &Scene, tag: Tag) -> [f32; 2] {
    let node = &scene.nodes[&tag];
    let content = content_size(scene, tag);
    let [_, _, w, h] = node.layout;
    let max = [(content[0] - w).max(0.0), (content[1] - h).max(0.0)];
    // Only the scroll axis moves.
    if node.style.horizontal {
        [max[0], 0.0]
    } else {
        [0.0, max[1]]
    }
}

fn clamp(scene: &Scene, tag: Tag, offset: [f32; 2]) -> [f32; 2] {
    let max = max_offset(scene, tag);
    [offset[0].clamp(0.0, max[0]), offset[1].clamp(0.0, max[1])]
}

fn axis(scene: &Scene, tag: Tag) -> usize {
    if scene.nodes[&tag].style.horizontal {
        0
    } else {
        1
    }
}

fn is_scroll_view(scene: &Scene, tag: Tag) -> bool {
    scene
        .nodes
        .get(&tag)
        .is_some_and(|n| n.kind == Kind::ScrollView && n.style.scroll_enabled)
}

fn ease_in_out(p: f64) -> f64 {
    if p < 0.5 {
        4.0 * p * p * p
    } else {
        1.0 - (-2.0 * p + 2.0).powi(3) / 2.0
    }
}

impl Scrolls {
    pub fn is_active(&self) -> bool {
        !self.motions.is_empty() || !self.dirty.is_empty()
    }

    pub fn remove(&mut self, tag: Tag) {
        self.motions.remove(&tag);
        self.deferred.retain(|&(t, _, _)| t != tag);
        self.dirty.remove(&tag);
        for d in self.drags.values_mut() {
            d.candidates.retain(|&c| c != tag);
            if d.claimed.is_some_and(|(c, _, _)| c == tag) {
                d.claimed = None;
            }
        }
    }

    fn set_offset(&mut self, scene: &mut Scene, tag: Tag, offset: [f32; 2]) {
        let offset = clamp(scene, tag, offset);
        let node = scene.nodes.get_mut(&tag).unwrap();
        if node.scroll_offset != offset {
            node.scroll_offset = offset;
            scene.paint_dirty = true;
            self.dirty.insert(tag);
            self.moved = true;
        }
    }

    /// Send the pending `onScroll` of `tag` (before another event of it, to keep the order).
    fn flush(&mut self, scene: &Scene, tag: Tag, events: &mut crate::render::EventBatch) {
        if self.dirty.remove(&tag) {
            emit(scene, tag, SCROLL, events);
        }
    }

    fn event(
        &mut self,
        scene: &Scene,
        tag: Tag,
        kind: u32,
        events: &mut crate::render::EventBatch,
    ) {
        self.flush(scene, tag, events);
        emit(scene, tag, kind, events);
    }

    /// End a running animation or momentum of `tag` where it is (a new scroll takes over).
    fn stop(&mut self, scene: &Scene, tag: Tag, events: &mut crate::render::EventBatch) {
        if let Some(m) = self.motions.remove(&tag) {
            if matches!(m, Motion::Momentum { .. } | Motion::Wheel { .. }) {
                self.event(scene, tag, MOMENTUM_END, events);
            }
        }
    }

    pub fn scroll_to(
        &mut self,
        scene: &mut Scene,
        tag: Tag,
        target: [f32; 2],
        animated: bool,
        now_ms: f64,
        events: &mut crate::render::EventBatch,
    ) {
        if !scene
            .nodes
            .get(&tag)
            .is_some_and(|n| n.kind == Kind::ScrollView)
        {
            return;
        }
        // As on React Native, a command runs after the layout of the commits before it (a
        // `contentOffset`, or a scroll right after new content).
        if scene.layout_dirty {
            self.deferred.push((tag, target, animated));
            return;
        }
        let target = clamp(scene, tag, target);
        let from = scene.nodes[&tag].scroll_offset;
        if target == from {
            return;
        }
        self.stop(scene, tag, events);
        if animated {
            self.motions.insert(
                tag,
                Motion::Animate {
                    from,
                    to: target,
                    start_ms: now_ms,
                },
            );
        } else {
            self.set_offset(scene, tag, target);
        }
    }

    /// A pointer event over `path` (deepest first).
    pub fn pointer(
        &mut self,
        scene: &mut Scene,
        input: PointerInput,
        path: &[Tag],
        events: &mut crate::render::EventBatch,
    ) -> PointerUse {
        let PointerInput {
            phase,
            id,
            pos,
            now_ms,
        } = input;
        match phase {
            1 => {
                let candidates: Vec<Tag> = path
                    .iter()
                    .copied()
                    .filter(|&t| is_scroll_view(scene, t))
                    .collect();
                if candidates.is_empty() {
                    return PointerUse::Forward;
                }
                // A press stops a moving list (as a touch on iOS).
                for &c in &candidates {
                    self.stop(scene, c, events);
                }
                self.drags.insert(
                    id,
                    Drag {
                        candidates,
                        start: pos,
                        claimed: None,
                        samples: vec![(now_ms, pos)],
                    },
                );
                PointerUse::Forward
            }
            2 => {
                let Some(drag) = self.drags.get_mut(&id) else {
                    return PointerUse::Forward;
                };
                drag.samples.push((now_ms, pos));
                drag.samples
                    .retain(|(t, _)| now_ms - t <= VELOCITY_WINDOW_MS);
                let mut result = PointerUse::Consumed;
                if drag.claimed.is_none() {
                    let delta = [pos[0] - drag.start[0], pos[1] - drag.start[1]];
                    let claim = drag.candidates.iter().copied().find(|&c| {
                        let a = axis(scene, c);
                        delta[a].abs() > SLOP && max_offset(scene, c)[a] > 0.0
                    });
                    let Some(c) = claim else {
                        return PointerUse::Forward;
                    };
                    drag.claimed = Some((c, scene.nodes[&c].scroll_offset, pos));
                    result = PointerUse::Claimed;
                    emit(scene, c, BEGIN_DRAG, events);
                }
                let (c, offset, at) = drag.claimed.unwrap();
                let a = axis(scene, c);
                let mut next = offset;
                next[a] = offset[a] - (pos[a] - at[a]);
                self.set_offset(scene, c, next);
                result
            }
            _ => {
                let Some(drag) = self.drags.remove(&id) else {
                    return PointerUse::Forward;
                };
                let Some((c, _, _)) = drag.claimed else {
                    return PointerUse::Forward;
                };
                self.event(scene, c, END_DRAG, events);
                let a = axis(scene, c);
                let samples: Vec<_> = drag
                    .samples
                    .iter()
                    .filter(|(t, _)| now_ms - t <= VELOCITY_WINDOW_MS)
                    .collect();
                if phase == 3 && samples.len() >= 2 {
                    let (t0, p0) = samples[0];
                    let (t1, p1) = samples[samples.len() - 1];
                    let dt = t1 - t0;
                    if dt > 0.0 {
                        let mut velocity = [0.0; 2];
                        velocity[a] = -((p1[a] - p0[a]) as f64) / dt;
                        if velocity[a].abs() >= MIN_VELOCITY {
                            emit(scene, c, MOMENTUM_BEGIN, events);
                            self.motions.insert(
                                c,
                                Motion::Momentum {
                                    velocity,
                                    last_ms: now_ms,
                                },
                            );
                        }
                    }
                }
                PointerUse::Consumed
            }
        }
    }

    /// A wheel event over `path` (deepest first), in logical px. A vertical wheel also scrolls
    /// a horizontal list, since a mouse has only that wheel.
    pub fn wheel(
        &mut self,
        scene: &mut Scene,
        path: &[Tag],
        delta: [f32; 2],
        now_ms: f64,
        events: &mut crate::render::EventBatch,
    ) -> bool {
        for &tag in path {
            if !is_scroll_view(scene, tag) {
                continue;
            }
            let a = axis(scene, tag);
            let d = if a == 0 && delta[0] == 0.0 {
                delta[1]
            } else {
                delta[a]
            };
            let from = scene.nodes[&tag].scroll_offset;
            let mut next = from;
            next[a] += d;
            if clamp(scene, tag, next) == from {
                continue; // at its end: the wheel goes to the list around it
            }
            if !matches!(self.motions.get(&tag), Some(Motion::Wheel { .. })) {
                self.stop(scene, tag, events);
            }
            self.set_offset(scene, tag, next);
            self.motions.insert(
                tag,
                Motion::Wheel {
                    until_ms: now_ms + WHEEL_QUIET_MS,
                },
            );
            return true;
        }
        false
    }

    /// Advance animations and momentum to `t_ms`, and send this frame's events.
    pub fn tick(&mut self, scene: &mut Scene, t_ms: f64, events: &mut crate::render::EventBatch) {
        let mut ended = Vec::new();
        let tags: Vec<Tag> = self.motions.keys().copied().collect();
        for tag in tags {
            if !scene.nodes.contains_key(&tag) {
                self.motions.remove(&tag);
                continue;
            }
            match self.motions.get_mut(&tag).unwrap() {
                Motion::Animate { from, to, start_ms } => {
                    let p = ((t_ms - *start_ms) / ANIMATION_MS).clamp(0.0, 1.0);
                    let e = ease_in_out(p) as f32;
                    let (from, to) = (*from, *to);
                    let at = [
                        from[0] + (to[0] - from[0]) * e,
                        from[1] + (to[1] - from[1]) * e,
                    ];
                    self.set_offset(scene, tag, at);
                    if p >= 1.0 {
                        ended.push(tag);
                    }
                }
                Motion::Momentum { velocity, last_ms } => {
                    let dt = (t_ms - *last_ms).max(0.0);
                    *last_ms = t_ms;
                    let decay = DECELERATION.powf(dt);
                    // Distance over dt with exponential decay: v (d^dt - 1) / ln d.
                    let k = (decay - 1.0) / DECELERATION.ln();
                    let step = [velocity[0] * k, velocity[1] * k];
                    *velocity = [velocity[0] * decay, velocity[1] * decay];
                    let slow = velocity[0].hypot(velocity[1]) < MIN_VELOCITY;
                    let from = scene.nodes[&tag].scroll_offset;
                    let next = [from[0] + step[0] as f32, from[1] + step[1] as f32];
                    self.set_offset(scene, tag, next);
                    let blocked = clamp(scene, tag, next) != next;
                    if slow || blocked {
                        ended.push(tag);
                    }
                }
                Motion::Wheel { until_ms } => {
                    if t_ms >= *until_ms {
                        ended.push(tag);
                    }
                }
            }
        }
        let mut dirty: Vec<Tag> = self.dirty.iter().copied().collect();
        dirty.sort_unstable();
        for tag in dirty {
            self.flush(scene, tag, events);
        }
        for tag in ended {
            self.motions.remove(&tag);
            emit(scene, tag, MOMENTUM_END, events);
        }
    }

    /// After a layout: content that got smaller pulls the offset back, as on iOS and Android.
    /// Then the `scrollTo` commands that waited for this layout run.
    pub fn after_layout(
        &mut self,
        scene: &mut Scene,
        now_ms: f64,
        events: &mut crate::render::EventBatch,
    ) {
        let tags: Vec<Tag> = scene
            .nodes
            .values()
            .filter(|n| n.kind == Kind::ScrollView && n.scroll_offset != [0.0, 0.0])
            .map(|n| n.tag)
            .collect();
        for tag in tags {
            let offset = scene.nodes[&tag].scroll_offset;
            self.set_offset(scene, tag, offset);
        }
        for (tag, target, animated) in std::mem::take(&mut self.deferred) {
            self.scroll_to(scene, tag, target, animated, now_ms, events);
        }
    }
}

fn emit(scene: &Scene, tag: Tag, kind: u32, events: &mut crate::render::EventBatch) {
    let Some(node) = scene.nodes.get(&tag) else {
        return;
    };
    let content = content_size(scene, tag);
    let [_, _, w, h] = node.layout;
    let [x, y] = node.scroll_offset;
    events.ops.extend([EV_SCROLL, tag, kind]);
    events.nums.extend(
        [x, y, content[0], content[1], w, h]
            .into_iter()
            .map(|v| v as f64),
    );
}
