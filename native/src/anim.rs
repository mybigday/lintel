//! Render-thread animations (§5, `NativeAnimation`), a subset of the Web Animations API: one
//! effect per spec, `fill: 'forwards'`,
//! composite replace, effect-level easing over linear keyframes.

use std::collections::HashMap;

use crate::scene::{Scene, TOp, Tag};

#[derive(Clone, Copy, Debug)]
pub enum Easing {
    Linear,
    CubicBezier([f32; 4]),
}

#[derive(Clone, Debug)]
pub struct Keyframe {
    pub offset: f32,
    pub transform: Option<Vec<TOp>>,
    pub opacity: Option<f32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Channel {
    Transform,
    Opacity,
}

#[derive(Clone, Debug)]
pub struct Spec {
    pub channel: Channel,
    pub keyframes: Vec<Keyframe>,
    pub easing: Easing,
    pub duration: f64,
    pub delay: f64,
    pub iterations: f64,
    /// WAAPI fill 'backwards'/'both': show the first keyframe during the delay.
    pub fill_backwards: bool,
}

pub struct Animation {
    pub tag: Tag,
    pub specs: Vec<Spec>,
    /// Set at the first tick, to the predicted present time of that frame.
    pub start: Option<f64>,
    pub finished: bool,
}

#[derive(Default)]
pub struct Animator {
    pub anims: HashMap<u32, Animation>,
}

impl Animator {
    pub fn start(&mut self, id: u32, tag: Tag, specs: Vec<Spec>) {
        self.anims.insert(
            id,
            Animation {
                tag,
                specs,
                start: None,
                finished: false,
            },
        );
    }

    /// WAAPI cancel: remove the fill values. The node goes back to its static props.
    pub fn stop(&mut self, id: u32, scene: &mut Scene) {
        if let Some(a) = self.anims.remove(&id) {
            self.recompute_node(a.tag, scene);
        }
    }

    /// Write the last keyframe into the static props of the node.
    pub fn apply_end(&mut self, id: u32, scene: &mut Scene) {
        let Some(a) = self.anims.get(&id) else { return };
        let Some(node) = scene.nodes.get_mut(&a.tag) else {
            return;
        };
        for spec in &a.specs {
            let Some(last) = spec.keyframes.last() else {
                continue;
            };
            match spec.channel {
                Channel::Transform => {
                    if let Some(t) = &last.transform {
                        node.style.transform = t.clone();
                    }
                }
                Channel::Opacity => {
                    if let Some(o) = last.opacity {
                        node.style.opacity = o;
                    }
                }
            }
        }
        scene.paint_dirty = true;
    }

    pub fn is_running(&self) -> bool {
        self.anims.values().any(|a| !a.finished)
    }

    /// Sample every animation at `t` (ms, predicted present time). Returns finished animation ids.
    pub fn tick(&mut self, t: f64, scene: &mut Scene) -> Vec<u32> {
        let mut finished = Vec::new();
        let mut touched: Vec<Tag> = Vec::new();
        for (id, a) in self.anims.iter_mut() {
            if a.finished {
                continue;
            }
            let start = *a.start.get_or_insert(t);
            let local = t - start;
            let mut all_done = true;
            for spec in &a.specs {
                let (progress, done) = iteration_progress(spec, local);
                all_done &= done;
                let Some(p) = progress else { continue };
                let Some(node) = scene.nodes.get_mut(&a.tag) else {
                    continue;
                };
                match spec.channel {
                    Channel::Transform => {
                        node.anim.transform = Some(sample_transform(&spec.keyframes, p))
                    }
                    Channel::Opacity => {
                        node.anim.opacity = Some(sample_opacity(&spec.keyframes, p))
                    }
                }
            }
            touched.push(a.tag);
            if all_done {
                a.finished = true;
                finished.push(*id);
            }
        }
        if !touched.is_empty() {
            scene.paint_dirty = true;
        }
        finished
    }

    /// Recompute the overrides of one node from the animations that remain on it.
    fn recompute_node(&mut self, tag: Tag, scene: &mut Scene) {
        if let Some(node) = scene.nodes.get_mut(&tag) {
            node.anim = Default::default();
        }
        scene.paint_dirty = true;
        // Remaining animations write their values again on the next tick. Finished ones hold their
        // last value (fill: forwards), so write it now.
        for a in self.anims.values().filter(|a| a.tag == tag && a.finished) {
            let Some(node) = scene.nodes.get_mut(&tag) else {
                return;
            };
            for spec in &a.specs {
                match spec.channel {
                    Channel::Transform => {
                        node.anim.transform = Some(sample_transform(&spec.keyframes, 1.0))
                    }
                    Channel::Opacity => {
                        node.anim.opacity = Some(sample_opacity(&spec.keyframes, 1.0))
                    }
                }
            }
        }
    }
}

/// Eased progress in [0, 1] within the current iteration, or None before the delay (no fill backwards).
/// The bool is true when the active interval has ended.
fn iteration_progress(spec: &Spec, local: f64) -> (Option<f32>, bool) {
    let t = local - spec.delay;
    if t < 0.0 {
        return (spec.fill_backwards.then(|| ease(spec.easing, 0.0)), false);
    }
    if spec.duration <= 0.0 {
        return (Some(1.0), spec.iterations.is_finite());
    }
    let total = spec.duration * spec.iterations;
    let (raw, done) = if spec.iterations.is_finite() && t >= total {
        (1.0, true)
    } else {
        ((t % spec.duration) / spec.duration, false)
    };
    (Some(ease(spec.easing, raw as f32)), done)
}

fn ease(e: Easing, x: f32) -> f32 {
    match e {
        Easing::Linear => x,
        Easing::CubicBezier([x1, y1, x2, y2]) => cubic_bezier(x1, y1, x2, y2, x),
    }
}

/// Solve the CSS cubic-bezier for y at x (Newton, then bisection).
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let bx =
        |t: f32| ((1.0 - 3.0 * x2 + 3.0 * x1) * t + (3.0 * x2 - 6.0 * x1)) * t * t + 3.0 * x1 * t;
    let by =
        |t: f32| ((1.0 - 3.0 * y2 + 3.0 * y1) * t + (3.0 * y2 - 6.0 * y1)) * t * t + 3.0 * y1 * t;
    let dx = |t: f32| {
        3.0 * (1.0 - 3.0 * x2 + 3.0 * x1) * t * t + 2.0 * (3.0 * x2 - 6.0 * x1) * t + 3.0 * x1
    };
    let mut t = x;
    for _ in 0..8 {
        let err = bx(t) - x;
        if err.abs() < 1e-5 {
            return by(t);
        }
        let d = dx(t);
        if d.abs() < 1e-6 {
            break;
        }
        t -= err / d;
    }
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    t = x;
    for _ in 0..30 {
        let v = bx(t);
        if (v - x).abs() < 1e-5 {
            break;
        }
        if v < x {
            lo = t;
        } else {
            hi = t;
        }
        t = (lo + hi) / 2.0;
    }
    by(t)
}

/// Find the keyframe pair around `p` and the local fraction between them.
fn segment<T: Clone>(
    kfs: &[Keyframe],
    p: f32,
    get: impl Fn(&Keyframe) -> Option<T>,
) -> Option<(T, T, f32)> {
    let frames: Vec<(f32, T)> = kfs
        .iter()
        .filter_map(|k| get(k).map(|v| (k.offset, v)))
        .collect();
    if frames.is_empty() {
        return None;
    }
    let mut iter = frames.into_iter();
    let (mut o0, mut v0) = iter.next().unwrap();
    for (o1, v1) in iter {
        if p <= o1 {
            let f = if o1 > o0 { (p - o0) / (o1 - o0) } else { 1.0 };
            return Some((v0, v1, f.clamp(0.0, 1.0)));
        }
        o0 = o1;
        v0 = v1;
    }
    // p is past the last keyframe: hold it.
    Some((v0.clone(), v0, 1.0))
}

pub fn sample_opacity(kfs: &[Keyframe], p: f32) -> f32 {
    match segment(kfs, p, |k| k.opacity) {
        Some((a, b, f)) => a + (b - a) * f,
        None => 1.0,
    }
}

pub fn sample_transform(kfs: &[Keyframe], p: f32) -> Vec<TOp> {
    match segment(kfs, p, |k| k.transform.clone()) {
        Some((a, b, f)) => interpolate_transform(&a, &b, f),
        None => Vec::new(),
    }
}

/// CSS transform interpolation when both lists have the same functions in the same order
/// (buildSpecs always emits TRANSFORM_ORDER). Otherwise fall back to a discrete step.
fn interpolate_transform(a: &[TOp], b: &[TOp], f: f32) -> Vec<TOp> {
    if a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.kind == y.kind) {
        return a
            .iter()
            .zip(b)
            .map(|(x, y)| TOp {
                kind: x.kind,
                value: x.value + (y.value - x.value) * f,
            })
            .collect();
    }
    if f < 0.5 {
        a.to_vec()
    } else {
        b.to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bezier_endpoints_and_linear() {
        assert!((cubic_bezier(0.0, 0.0, 1.0, 1.0, 0.3) - 0.3).abs() < 1e-3);
        // ease (0.25, 0.1, 0.25, 1) at 0.5 is about 0.8024.
        assert!((cubic_bezier(0.25, 0.1, 0.25, 1.0, 0.5) - 0.8024).abs() < 2e-3);
    }

    #[test]
    fn progress_respects_delay_and_fill() {
        let spec = Spec {
            channel: Channel::Opacity,
            keyframes: vec![],
            easing: Easing::Linear,
            duration: 100.0,
            delay: 50.0,
            iterations: 1.0,
            fill_backwards: false,
        };
        assert_eq!(iteration_progress(&spec, 10.0).0, None);
        assert_eq!(iteration_progress(&spec, 100.0), (Some(0.5), false));
        assert_eq!(iteration_progress(&spec, 1000.0), (Some(1.0), true));
    }
}
